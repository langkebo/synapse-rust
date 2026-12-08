#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod account_deactivation_purge_tests;
mod admin_register_controls_tests;
mod api_account_data_routes_tests;
mod api_account_status_tests;
mod api_admin_audit_tests;
mod api_admin_federation_tests;
mod api_admin_rbac_wire_tests;
mod api_admin_room_lifecycle_tests;
mod api_admin_target_guard_tests;
mod api_admin_user_lifecycle_tests;
mod api_appservice_p1_tests;
mod api_appservice_tests;
mod api_auth_routes_tests;
mod api_background_update_routes_tests;
mod api_beacon_location_tests;
#[cfg(feature = "burn-after-read")]
mod api_burn_after_read_redaction_tests;
mod api_captcha_routes_tests;
mod api_content_scanner_integration_tests;
mod api_create_room_auth_tests;
mod api_delayed_event_schedule_tests;
mod api_delayed_state_event_tests;
mod api_delayed_sticky_dispatch_tests;
mod api_device_key_purge_tests;
mod api_device_presence_tests;
mod api_device_routes_tests;
mod api_dm_encryption_tests;
mod api_e2ee_advanced_tests;
mod api_enhanced_features_tests;
mod api_error_compliance_tests;
mod api_feature_flags_tests;
#[cfg(all(feature = "burn-after-read", feature = "friends"))]
mod api_federation_burn_receipt_tests;
mod api_federation_join_key_fetch_priority_tests;
mod api_federation_key_fetch_limits_tests;
mod api_federation_tests;
mod api_federation_transaction_tests;
mod api_friend_blocked_admission_tests;
mod api_friend_dm_privacy_tests;
mod api_friend_routes_tests;
mod api_history_visibility_tests;
mod api_input_validation_tests;
mod api_invite_blocklist_e2e_tests;
mod api_invite_blocklist_routes_tests;
mod api_key_backup_route_table_tests;
mod api_media_quota_routes_tests;
mod api_media_routes_tests;
mod api_megolm_rotation_tests;
mod api_module_admin_routes_tests;
mod api_msc3912_redaction_cascade_tests;
mod api_msc4512_proxy_tests;
mod api_one_time_invite_routes_tests;
mod api_placeholder_contract_p0_tests;
mod api_placeholder_contract_p1p2_tests;
mod api_power_levels_v12_creator_tests;
mod api_privacy_posture_tests;
mod api_profile_tests;
mod api_protocol_alignment_tests;
mod api_public_rooms_tests;
mod api_push_pushers_routes_tests;
mod api_rate_limit_contract_tests;
mod api_reactions_send_routes_tests;
mod api_refresh_token_routes_tests;
mod api_registration_token_admin_routes_tests;
mod api_relations_authorization_tests;
mod api_rendezvous_routes_tests;
mod api_room_event_report_routes_tests;
mod api_room_retention_tests;
mod api_room_summary_routes_tests;
mod api_room_sync_tests;
mod api_route_ledger_tests;
mod api_route_snapshots_tests;
mod api_search_thread_tests;
mod api_security_headers_tests;
mod api_security_vuln_fix_tests;
mod api_server_notification_admin_routes_tests;
mod api_sliding_sync_routes_tests;
mod api_space_lifecycle_routes_tests;
mod api_space_routes_tests;
mod api_sticky_event_tests;
mod api_sticky_state_event_tests;
mod api_sync_filter_tests;
mod api_sync_isolation_rate_limit_tests;
mod api_telemetry_alerts_tests;
mod api_telemetry_routes_tests;
mod api_thread_read_routes_tests;
mod api_to_device_rate_limit_tests;
mod api_typing_routes_tests;
mod api_verification_relay_tests;
mod api_widget_tests;
mod api_worker_heartbeat_stats_tests;
mod api_worker_replication_auth_tests;
mod api_worker_surface_gate_tests;
mod api_worker_topology_tests;
mod burn_media_tests;
mod cache_tests;
mod cleanup_tests;
#[path = "../common/mod.rs"]
mod common;
mod database_integrity_tests;
mod federation_error_tests;
mod federation_existence_leak_tests;
mod metrics_tests;
// W8 / NEW-05：MSC4108 rendezvous 的**真实 HTTP 往返**（真 router + 真库）。
// 与 `tests/unit/msc4108_rendezvous_route_tests.rs`（只锁路由台账面）互补，
// 后者此前有 12 个"断言自己抄的字面量"的用例，改坏生产代码也不会红。
mod msc4108_rendezvous_route_tests;
// MSC4388：sequence_token CAS 中转（真 router + 真 HTTP）。
mod msc4388_rendezvous_route_tests;
mod password_hash_pool_tests;
mod protocol_compliance_tests;
mod regex_cache_tests;
mod rtc_transports_tests;
mod third_party_rules_event_paths_tests;
mod transaction_tests;
mod voice_routes_tests;
mod worker_event_bus_tests;
mod worker_task_recovery_tests;

#[cfg(feature = "beacons")]
mod beacon_storage_tests_migrated;
mod cross_signing_storage_tests_migrated;
mod device_list_federation_visibility_tests;
mod device_storage_tests_migrated;
mod event_report_rate_limit_tests;
mod event_storage_tests_migrated;
mod event_txn_soft_fail_tests_migrated;
mod feature_flags_storage_tests_migrated;
mod federation_blacklist_storage_tests_migrated;
mod filter_storage_tests_migrated;
mod friend_room_storage_tests_migrated;
mod key_backup_recovery_tests;
mod key_backup_storage_tests_migrated;
mod membership_storage_tests_migrated;
mod openid_token_storage_tests_migrated;
mod permission_escalation_tests;
mod presence_storage_tests_migrated;
mod receipt_storage_tests_migrated;
mod refresh_token_storage_tests_migrated;
mod retention_storage_tests_migrated;
mod room_alias_storage_tests_migrated;
mod room_summary_storage_tests_migrated;
mod room_tag_storage_tests_migrated;
mod server_router_assembly_tests;
mod sliding_sync_storage_tests_migrated;
mod state_groups_backfill_tests;
mod state_groups_idempotency_tests;
mod state_groups_storage_tests_migrated;
mod thread_storage_tests_migrated;
mod threepid_storage_tests_migrated;
mod token_storage_tests_migrated;
mod user_storage_tests_migrated;

// Service tests migrated from tests/unit/
mod admin_registration_service_tests_migrated;
mod auth_service_coverage_tests;
mod auth_service_tests_migrated;
mod captcha_tests_migrated;
mod exception_tests_migrated;
mod feature_flag_service_tests_migrated;
mod federation_service_tests_migrated;
mod invite_blocklist_tests_migrated;
#[cfg(feature = "voip-tracking")]
mod matrixrtc_tests_migrated;
mod register_enumeration_tests;
mod registration_service_tests_migrated;
mod relations_service_tests_migrated;
mod request_token_enumeration_tests;
mod room_service_tests_migrated;
mod sliding_sync_service_tests_migrated;
mod sync_handlers_coverage_tests;
mod sync_path_equivalence_tests;
mod sync_service_tests_migrated;
mod to_device_sync_tests_migrated;
mod uia_service_tests_migrated;

// D-36 守卫 B：生产 INSERT 列覆盖 CATALOG 检查（迁移模板 schema）。
mod insert_column_coverage_tests;
// D-07 / D-08：device_keys 存储的变更记录与 OTK 发放顺序（迁移模板 schema）。
mod e2ee_device_keys_storage_tests;

// Schema contract tests migrated from tests/unit/
mod db_schema_smoke_tests_migrated;
mod e2ee_audit_service_tests;
mod schema_contract_p0_tests_migrated;
mod schema_contract_room_summary_queue_driver_tests_migrated;
mod space_children_service_tests;
mod stream_position_tests;

mod nullable_decode_tests;

#[cfg(test)]
mod coverage_shape_only_tests;

use std::sync::Arc;
use std::sync::Once;
use std::time::{Duration, Instant};

static TRACING_INIT: Once = Once::new();

fn init_tracing() {
    TRACING_INIT.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .with_target(false)
            .try_init();
    });
}

pub fn with_local_connect_info(mut request: hyper::Request<axum::body::Body>) -> hyper::Request<axum::body::Body> {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    let local_addr: SocketAddr = "127.0.0.1:65530".parse().expect("valid loopback socket addr");
    request.extensions_mut().insert(ConnectInfo(local_addr));
    request
}

/// Re-export of the single "is a database required here?" decision.
///
/// The implementation lives in `tests/common/mod.rs` because that module is
/// compiled into **both** the `--test unit` and `--test integration` binaries
/// (`#[path = "../common/mod.rs"]`). Keeping a second copy here is what iron
/// rule 2 forbids; `common::integration_tests_required` is the one
/// implementation, and this alias preserves the integration-side name used by
/// `skip_or_fail_without_db` and the pool helpers below.
pub(crate) use common::integration_tests_required;

/// Fail closed when a DB-backed fixture could not be built.
///
/// 18 call sites (`api_route_ledger_tests` × 16, `api_key_backup_route_table_tests` × 2)
/// used to `return` straight from the `else` arm, so under CI — where a database
/// *is* available — the tests silently "passed" without running a single assertion.
/// That is the only end-to-end guard for the ledger contract chain
/// (`route_manifest → router_ledger → ledger_export → SDK`), so the chain was
/// never actually validated. See `docs/archive/audit/PROJECT_ACTUAL_ISSUES_2026-09-14.md` §2.5.
/// `database_integrity_tests` × 5 hit the same silent skip through
/// `connect_integrity_pool()` returning `None`, and now route through this helper too.
///
/// 2026-10-18（`BACKEND_OPEN_ISSUES_HANDOFF_2026-10-18.md` §1.1）：这里**不再**有
/// 软跳过分支。`cargo test` 把 `return` 记为 `ok`，于是没有数据库的机器会在几十
/// 毫秒内拿到一份全绿的集成套件。跳过即通过比失败更危险——它让"全绿"失去意义。
/// 只跑不依赖数据库的用例时，请显式过滤（例如 `-- --skip api_`）。
pub(crate) fn skip_or_fail_without_db() {
    panic!(
        "integration test database is not available: refusing to skip-as-pass. \
         Set TEST_DATABASE_URL (e.g. postgresql://synapse:synapse@localhost:55432/synapse_test) \
         and make sure the schema is migrated; the ledger contract chain must not pass without \
         running (see BACKEND_OPEN_ISSUES_HANDOFF_2026-10-18.md §1.1)."
    );
}

/// Fail closed when a fixture precondition (schema extension, registration, …)
/// is unavailable for a reason other than "no database at all".
///
/// Same contract as [`skip_or_fail_without_db`]: a test that cannot run must
/// fail, not print `Skipping …` and return `ok`.
pub(crate) fn fail_closed(reason: &str) -> ! {
    panic!("refusing to skip-as-pass: {reason}");
}

fn integration_test_setup_timeout() -> Duration {
    let default_secs = if integration_tests_required() { 600 } else { 120 };
    let minimum_secs = synapse_test_utils::configured_test_db_init_timeout().as_secs().saturating_add(60);
    let secs = std::env::var("INTEGRATION_TEST_SETUP_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or_else(|| default_secs.max(minimum_secs));
    Duration::from_secs(secs)
}

fn describe_integration_test_setup(mode: &str, elapsed: Duration) -> String {
    let database_url_source = if std::env::var_os("TEST_DATABASE_URL").is_some() {
        "TEST_DATABASE_URL"
    } else if std::env::var_os("DATABASE_URL").is_some() {
        "DATABASE_URL"
    } else {
        "built-in localhost fallbacks"
    };

    format!(
        "mode={mode}, elapsed={elapsed:?}, database_url_source={database_url_source}, \
         TEST_ISOLATED_SCHEMAS={}, TEST_DB_CONNECT_TIMEOUT_SECS={}, TEST_DB_INIT_TIMEOUT_SECS={}",
        std::env::var("TEST_ISOLATED_SCHEMAS").unwrap_or_else(|_| "<unset>".to_string()),
        std::env::var("TEST_DB_CONNECT_TIMEOUT_SECS").unwrap_or_else(|_| "<default>".to_string()),
        std::env::var("TEST_DB_INIT_TIMEOUT_SECS").unwrap_or_else(|_| "<default>".to_string()),
    )
}

async fn prepare_test_pool_with_fallback() -> Result<Arc<sqlx::PgPool>, String> {
    let use_isolated =
        std::env::var("TEST_ISOLATED_SCHEMAS").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false);

    if use_isolated {
        return synapse_test_utils::prepare_isolated_test_pool().await;
    }

    match synapse_test_utils::prepare_shared_test_pool().await {
        Ok(pool) => Ok(pool),
        Err(error) if should_fallback_to_isolated_pool(&error) => {
            eprintln!("Shared test schema clone failed ({error}); retrying with isolated schema initialization");
            synapse_test_utils::prepare_isolated_test_pool().await
        }
        Err(error) => Err(error),
    }
}

pub async fn get_test_pool() -> Option<Arc<sqlx::PgPool>> {
    init_tracing();
    // 关键修复（pool timed out 根因）：不再使用 TEST_POOL OnceCell 缓存。
    // 每个 #[tokio::test] 都会创建独立的 tokio runtime；sqlx pool 的连接绑定
    // 在创建它的 runtime 上，一旦该 runtime drop，连接即僵尸化且无法被后续
    // runtime 复用。跨 runtime 共享 pool 时，后续测试 acquire 会卡在已失效的
    // 连接上，最终报 "pool timed out while waiting for an open connection"
    // （复现于 api_rate_limit_contract_tests 等）。因此每次调用返回隔离 schema
    // 的独立 pool，与 require_test_pool() 语义一致。
    // 与 get_test_pool() 同一段 env-var 解析：宽行宽时 fmt 会拆，这里保持单行。
    let use_isolated =
        std::env::var("TEST_ISOLATED_SCHEMAS").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false);
    let mode = if use_isolated { "isolated-schema" } else { "shared-template-schema" };
    let setup_timeout = integration_test_setup_timeout();
    let started = Instant::now();

    let result = match tokio::time::timeout(setup_timeout, prepare_test_pool_with_fallback()).await {
        Ok(result) => result,
        Err(_) => Err(format!(
            "integration test database setup timed out after {setup_timeout:?}. \
             Set INTEGRATION_TEST_SETUP_TIMEOUT_SECS to override, or INTEGRATION_TESTS_REQUIRED=1/CI=1 to fail hard.",
        )),
    };

    match result {
        Ok(pool) => {
            eprintln!(
                "Integration test database schema ready: {}",
                describe_integration_test_setup(mode, started.elapsed())
            );
            Some(pool)
        }
        Err(error) => {
            // 2026-10-18：不再按 CI 开关决定是否 panic —— 跳过即通过会让
            // 套件在无数据库时"全绿"（BACKEND_OPEN_ISSUES_HANDOFF_2026-10-18.md §1.1）。
            panic!(
                "Integration test schema setup failed: {}; {}. \
                 Refusing to skip-as-pass: without a database these assertions never run.",
                error,
                describe_integration_test_setup(mode, started.elapsed())
            );
        }
    }
}

fn should_fallback_to_isolated_pool(error: &str) -> bool {
    error.contains("out of shared memory")
        // 共享 clone 的真实失败前缀是 `clone of {schema} from {template} failed:`
        // （synapse_common::test_isolation::clone_schema_from_template）。曾有
        // "failed to clone template" 匹配词，但代码库中没有任何产生方 —— 死匹配器，
        // 导致模板重建窗口的 "schema ... does not exist" 竞态直接 panic 而非回退。
        || error.contains("clone of ")
        || error.contains("template schema initialization")
}

/// Returns an isolated schema pool for each call, bypassing the shared
/// `TEST_POOL` OnceCell cache.
///
/// Previously this returned the shared `TEST_POOL`, which caused two problems:
/// 1. PoolTimedOut: `#[tokio::test]` creates isolated runtimes; sqlx pool
///    connections from other runtimes become isolated (project memory known issue).
/// 2. Data interference: parallel tests shared the same schema and data.
///
/// Now each call returns a fresh schema cloned from the template (fast —
/// ~100x faster than re-running migrations), providing per-test isolation.
pub async fn require_test_pool() -> Arc<sqlx::PgPool> {
    crate::common::ensure_schema_exit_hook();
    init_tracing();
    // 行为对齐 get_test_pool()：先试 shared template schema，失败时按
    // should_fallback_to_isolated_pool 自动回退到 isolated schema
    // （解决本地 8 线程并发时 test_template_v2 schema 偶发不存在导致
    // 128/1396 集成测试假失败的根因）。CI / INTEGRATION_TESTS_REQUIRED=1
    // 模式下，preparation 整体失败才 panic；本地非 required 模式下回退
    // 到 isolated 后仍失败才 panic，保留对真实 schema 损坏的硬检测。
    let setup_timeout = integration_test_setup_timeout();
    let result = match tokio::time::timeout(setup_timeout, prepare_test_pool_with_fallback()).await {
        Ok(result) => result,
        Err(_) => Err(format!(
            "integration test database setup timed out after {setup_timeout:?}. \
             Set INTEGRATION_TEST_SETUP_TIMEOUT_SECS to override, or INTEGRATION_TESTS_REQUIRED=1/CI=1 to fail hard.",
        )),
    };

    match result {
        Ok(pool) => pool,
        Err(error) => {
            if integration_tests_required() {
                panic!(
                    "Integration test requires database setup. For local runs, start PostgreSQL and apply migrations first; in CI this must already succeed. Error: {error}"
                );
            }
            panic!(
                "Integration test requires database setup but schema preparation failed: {error}. \
                 Set INTEGRATION_TESTS_REQUIRED=1 to surface this as a hard failure."
            );
        }
    }
}

pub fn clear_test_cache() {}

/// Mutable access to the container config for test wiring.
///
/// `ServiceContainer` stores its config as an `Arc<Config>` (shared,
/// read-only at runtime), so integration tests must use clone-on-write to
/// tweak federation flags, server names, rate limits, etc. before the router
/// is assembled.
pub fn config_mut(container: &mut synapse_services::ServiceContainer) -> &mut synapse_common::Config {
    std::sync::Arc::make_mut(&mut container.core.config)
}

static DEFAULT_APP: tokio::sync::OnceCell<Option<(axum::Router, synapse_web::routes::state::AppState)>> =
    tokio::sync::OnceCell::const_new();

static FEDERATION_APP: tokio::sync::OnceCell<Option<(axum::Router, synapse_web::routes::state::AppState)>> =
    tokio::sync::OnceCell::const_new();

pub async fn setup_test_app() -> Option<axum::Router> {
    let cached = DEFAULT_APP.get_or_init(|| async { build_test_app(|_| {}).await }).await;
    cached.as_ref().map(|(app, _)| app.clone())
}

pub async fn setup_test_app_with_config<F>(configure: F) -> Option<(axum::Router, synapse_web::routes::state::AppState)>
where
    F: FnOnce(&mut synapse_services::ServiceContainer),
{
    build_test_app(configure).await
}

pub async fn setup_test_app_with_state() -> Option<(axum::Router, synapse_web::routes::state::AppState)> {
    let cached = FEDERATION_APP
        .get_or_init(|| async {
            build_test_app(|container| {
                config_mut(container).federation.allow_ingress = true;
            })
            .await
        })
        .await;
    cached.as_ref().map(|(app, state)| (app.clone(), state.clone()))
}

async fn build_test_app<F>(configure: F) -> Option<(axum::Router, synapse_web::routes::state::AppState)>
where
    F: FnOnce(&mut synapse_services::ServiceContainer),
{
    use synapse_rust::cache::{CacheConfig, CacheManager};
    use synapse_services::ServiceContainer;
    use synapse_web::routes::state::AppState;

    let pool = get_test_pool().await?;
    let cache = std::sync::Arc::new(CacheManager::new(&CacheConfig::default()));
    let mut container = ServiceContainer::new_test_with_pool_and_cache(pool, cache.clone()).await;
    configure(&mut container);
    let state = AppState::new(container, cache);

    let app = production_app(state.clone());
    Some((app, state))
}

pub async fn setup_test_app_with_pool(
) -> Option<(axum::Router, Arc<sqlx::PgPool>, Arc<synapse_rust::cache::CacheManager>)> {
    let cached = DEFAULT_APP.get_or_init(|| async { build_test_app(|_| {}).await }).await;
    cached.as_ref().map(|(app, state)| {
        let pool = state.services.account.user_storage.pool().clone();
        let cache = state.cache.clone();
        (app.clone(), pool, cache)
    })
}

// ============================================================================
// DB Isolation Infrastructure (Phase 4 — TestContext + setup_fresh_test_app)
// ============================================================================
//
// Project memory mandates:
// - "Integration tests must use TestContext for isolated database environments"
// - "Test database connections must use acquire_with_retry with exponential backoff"
// - "Destructive tests (e.g., DROP TABLE) must use SerialGuard for mutual exclusion"
// - "Test setup must use setup_fresh_test_app() instead of setup_test_app()"
//
// These utilities provide per-test isolated schema pools (via
// prepare_shared_test_pool / prepare_isolated_test_pool), bypassing the
// OnceCell-cached DEFAULT_APP that causes parallel test data interference.

/// Per-test isolated context: owns a fresh app + state + pool, each backed by
/// a unique schema cloned from the template. Dropping the context returns the
/// schema to the pool (TRUNCATEd) for reuse by subsequent tests — this is the
/// P0 optimization that makes integration tests 15-20x faster.
///
/// For tests that modify schema structure (DROP TABLE, ALTER, etc.), use
/// `TestContext::new_isolated()` instead, which runs full migrations and does
/// NOT return the schema to the pool.
///
/// Usage:
/// ```ignore
/// #[tokio::test]
/// async fn my_test() {
///     let Some(ctx) = TestContext::new().await else { return };
///     let app = &ctx.app;
///     // ... test body ...
/// }
/// ```
pub struct TestContext {
    pub app: axum::Router,
    pub state: synapse_web::routes::state::AppState,
    pub pool: Arc<sqlx::PgPool>,
    // Schema 租约不再作为独立字段持有，而是通过 `state.test_schema_lease` 绑定到
    // AppState/Router 生命周期（见 build()）。这样 `setup_fresh_test_app*` 系列
    // 丢弃 TestContext 时，租约仍随返回的 Router 存活，schema 不会被提前 TRUNCATE
    // 并归还池（并发下被其它测试复用 → 数据竞态 → 401「User not found」）。
}

/// Whether a test database is reachable, resolved **once per process**.
///
/// Resolved once rather than per test because a failed resolution re-probes
/// every candidate URL; `resolve_test_database_url`'s own cache only remembers
/// *success*, so re-probing in each of ~1.4k tests would recreate exactly the
/// connection churn that cache was added to remove (P0-1 gate-drift).
static TEST_DATABASE: tokio::sync::OnceCell<Result<(), String>> = tokio::sync::OnceCell::const_new();

/// Panic unless a test database is reachable.
///
/// 2026-10-18：这里曾经返回 `bool`，`false` 时所有 DB 用例走
/// `let Some(app) = ... else { return; };` —— libtest 把 `return` 记为 `ok`，
/// 于是没有数据库的机器会在 ~0.04s 内拿到一份全绿套件（实测 47 条）。
/// 现在改成 fail-closed：没有数据库就让用例**失败**，而不是"静默通过"。
/// 只跑非 DB 用例请用测试过滤（例如 `-- --skip api_`）。
async fn require_test_database() {
    let outcome =
        TEST_DATABASE.get_or_init(|| async { synapse_test_utils::resolve_test_database_url().await.map(|_| ()) }).await;

    if let Err(cause) = outcome {
        panic!(
            "\n[integration] No reachable test database: {cause}\n\
             [integration] DB-backed integration tests no longer skip-as-pass; refusing to run.\n\
             [integration] Set TEST_DATABASE_URL (e.g. \
             postgresql://synapse:synapse@localhost:55432/synapse_test) and migrate it \
             (see BACKEND_OPEN_ISSUES_HANDOFF_2026-10-18.md §1.1).\n"
        );
    }
}

impl TestContext {
    /// Create a new isolated context using the schema pool (fast — reuses
    /// TRUNCATEd schemas from previous tests, ~15-20x faster than cloning).
    pub async fn new() -> Option<Self> {
        Self::build(false).await
    }

    /// Create a new isolated context using the isolated migration path (slow,
    /// runs all migrations from scratch). Use for tests that modify schema.
    /// The schema is NOT returned to the pool.
    pub async fn new_isolated() -> Option<Self> {
        Self::build(true).await
    }

    async fn build(isolated: bool) -> Option<Self> {
        init_tracing();
        // The atexit drain is what actually drops this test's schema: the
        // release path is lease-guarded and reports `Retry` while the pool is
        // closing, and nextest exits right after. Without this call the drain
        // is never registered in this process and **every** test leaks a
        // `test_*` schema (measured 2026-10-20: 13 tests -> 13 residual).
        crate::common::ensure_schema_exit_hook();

        // 2026-10-18：数据库不可达时 **panic**，不再 `return None`。
        // 以前 `None` 会让每个用例走 `else { return; }`，libtest 记为 `ok`
        // —— 基础设施故障被折叠成"通过"（实测 47 条 / 0.04s）。
        // Setup failures 同样 panic；整个 `Option` 返回值仅为兼容既有
        // ~50 个 `let Some(..) else { return; }` 调用点，实际恒为 `Some`。
        require_test_database().await;

        let (pool, lease) = if isolated {
            // Isolated path: run full migrations, no pooling
            let pool = match synapse_test_utils::prepare_isolated_test_pool().await {
                Ok(pool) => pool,
                Err(error) => panic!(
                    "integration setup failed (isolated migration path): {error}\n\
                     This is an infrastructure failure, not a missing database — the test would \
                     otherwise pass vacuously."
                ),
            };
            (pool, None)
        } else {
            // Pooled path: acquire from schema pool (fast) or clone (first N tests)
            let lease = match synapse_test_utils::acquire_pooled_schema().await {
                Ok(lease) => lease,
                Err(error) => panic!(
                    "integration setup failed (pooled schema acquisition): {error}\n\
                     This is an infrastructure failure, not a missing database — the test would \
                     otherwise pass vacuously."
                ),
            };
            let pool = lease.pool.clone();
            (pool, Some(lease))
        };

        let cache = Arc::new(synapse_rust::cache::CacheManager::new(&synapse_rust::cache::CacheConfig::default()));
        let container =
            synapse_services::ServiceContainer::new_test_with_pool_and_cache(pool.clone(), cache.clone()).await;

        let mut state = synapse_web::routes::state::AppState::new(container, cache);
        // 把 schema 租约绑定到 AppState（随 Router 生命周期），而非 TestContext。
        // 否则 `setup_fresh_test_app*` 系列（TestContext::new().map(|ctx| ctx.app)）
        // 会立即 drop 租约 → 后台 TRUNCATE 清空 schema → 并发下被复用 → 数据竞态。
        state.test_schema_lease = lease.map(Arc::new);
        let app = production_app(state.clone());
        Some(Self { app, state, pool })
    }
}

/// Build a fresh test app with an isolated schema pool, bypassing the OnceCell
/// cache. Each call returns a NEW app + state + pool, so tests do not share data.
///
/// This is the mandated replacement for `setup_test_app()` per project memory:
/// "Test setup must use setup_fresh_test_app() instead of setup_test_app() to
/// ensure isolated AppState and CacheManager".
pub async fn setup_fresh_test_app() -> Option<axum::Router> {
    TestContext::new().await.map(|ctx| ctx.app)
}

/// Build the app through the **production** router assembly.
///
/// `synapse_web::routes::create_router` is only the route table. The server wraps
/// it in six layers — body limit, HTTP RED metrics, request debug, request
/// timeout, tracing, and the 413→`M_TOO_LARGE` rewriter
/// (`synapse_rust::server::router::build_router`). Assembling the harness the same
/// way keeps those layers under test instead of hiding them; see P-19 in
/// `docs/synapse-rust-vs-synapse-comparison.md` and
/// `tests/integration/server_router_assembly_tests.rs` (which pins the two
/// observables and would go red if this stopped going through `build_router`).
pub fn production_app(state: synapse_web::routes::state::AppState) -> axum::Router {
    let config = (*state.services.core.config).clone();
    synapse_rust::server::build_router(state, &config)
}

/// Build a fresh test app with state, bypassing the OnceCell cache.
pub async fn setup_fresh_test_app_with_state() -> Option<(axum::Router, synapse_web::routes::state::AppState)> {
    TestContext::new().await.map(|ctx| (ctx.app, ctx.state))
}

/// Build a fresh test app with an isolated schema (runs migrations from scratch).
/// Use for destructive tests that modify schema (DROP TABLE, ALTER, etc.).
pub async fn setup_fresh_isolated_test_app() -> Option<axum::Router> {
    TestContext::new_isolated().await.map(|ctx| ctx.app)
}

/// Build a fresh test app with pool + cache, bypassing the OnceCell cache.
/// Drop-in replacement for `setup_test_app_with_pool()` — same return shape
/// `(Router, Arc<PgPool>, Arc<CacheManager>)` but each call gets an isolated schema.
pub async fn setup_fresh_test_app_with_pool(
) -> Option<(axum::Router, Arc<sqlx::PgPool>, Arc<synapse_rust::cache::CacheManager>)> {
    let ctx = TestContext::new().await?;
    let cache = ctx.state.cache.clone();
    Some((ctx.app, ctx.pool, cache))
}

/// Build a fresh test app with custom container configuration, bypassing the
/// OnceCell cache. Drop-in replacement for `setup_test_app_with_config()` —
/// same signature but uses an isolated schema pool instead of `get_test_pool()`.
pub async fn setup_fresh_test_app_with_config<F>(
    configure: F,
) -> Option<(axum::Router, synapse_web::routes::state::AppState)>
where
    F: FnOnce(&mut synapse_services::ServiceContainer),
{
    use synapse_rust::cache::{CacheConfig, CacheManager};
    use synapse_services::ServiceContainer;
    use synapse_web::routes::state::AppState;

    crate::common::ensure_schema_exit_hook();
    // ⚠️ 与 `TestContext::build` **同口径**：数据库不可达 / schema 建池失败时 **panic**，
    // 不再返回 `None`。此前这里是 `prepare_shared_test_pool().await.ok()?`，而它的调用点全是
    // `let Some(..) else { return; }` ⇒ 基础设施故障被折叠成"通过"。
    //
    // 实测（2026-10-25，`docs/audit/TEST_COMPROMISE_AUDIT_2026-10-25.md` §2）：DB 不可达时
    // 语音上传体积上限 4 条 + 媒体 2 MiB 边界 3 条 + worker surface gate 2 条**全部 PASS**、
    // 耗时 30s（耗在连接重试，比真跑的 6s 还慢）—— 9 条安全边界用例一条断言都没执行。
    //
    // 这 9 条为什么非用本入口不可：它们要改 `ServiceContainer` 配置（如 `max_upload_size`），
    // 而能改配置的入口只有这一个 ⇒ fail-open 直接把最关键的测试降级了。
    require_test_database().await;
    let pool = match synapse_test_utils::prepare_shared_test_pool().await {
        Ok(pool) => pool,
        Err(error) => panic!(
            "integration setup failed (shared pool for the `with_config` entry point): {error}\n\
             This is an infrastructure failure, not a missing database — the test would \
             otherwise pass vacuously without running a single assertion."
        ),
    };
    let cache = std::sync::Arc::new(CacheManager::new(&CacheConfig::default()));
    let mut container = ServiceContainer::new_test_with_pool_and_cache(pool, cache.clone()).await;
    configure(&mut container);
    let state = AppState::new(container, cache);
    let app = production_app(state.clone());
    Some((app, state))
}

/// Retry a pool-acquiring operation with exponential backoff. Handles
/// PoolTimedOut and PoolClosed errors by retrying up to 5 times.
///
/// Project memory: "Test database connections must use acquire_with_retry
/// with exponential backoff to handle connection pool contention".
///
/// Usage:
/// ```ignore
/// let pool = ctx.pool.clone();
/// let result: sqlx::Result<i64> = acquire_with_retry(|| async move {
///     sqlx::query_scalar("SELECT 1").fetch_one(&*pool).await
/// }).await;
/// ```
pub async fn acquire_with_retry<F, Fut, T>(op: F) -> Result<T, sqlx::Error>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<T, sqlx::Error>>,
{
    let mut delay = std::time::Duration::from_millis(100);
    let max_attempts = 5;
    for attempt in 0..max_attempts {
        match op().await {
            Ok(result) => return Ok(result),
            Err(ref e) if attempt < max_attempts - 1 && is_retryable_pool_error(e) => {
                eprintln!("acquire_with_retry: attempt {} failed with {}, retrying after {:?}", attempt + 1, e, delay);
                // sleep-reason: 连接池获取的指数退避（生产同款策略，不是测试等待）
                tokio::time::sleep(delay).await;
                delay = delay.saturating_mul(2);
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn is_retryable_pool_error(error: &sqlx::Error) -> bool {
    matches!(error, sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed) || error.to_string().contains("connection")
}

/// Mutual exclusion guard for destructive tests (DROP TABLE, TRUNCATE, etc.)
/// that cannot run in parallel with other tests.
///
/// Project memory: "Destructive tests (e.g., DROP TABLE) must use SerialGuard
/// for mutual exclusion".
///
/// Usage:
/// ```ignore
/// #[tokio::test]
/// async fn destructive_test() {
///     let _guard = serial_guard().await;
///     // ... destructive operations ...
/// }
/// ```
static SERIAL_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct SerialGuard {
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

pub async fn serial_guard() -> SerialGuard {
    SerialGuard { _guard: SERIAL_TEST_LOCK.lock().await }
}

pub async fn get_admin_token(app: &axum::Router) -> (String, String) {
    register_admin_token(app, Some("admin")).await
}

pub async fn get_super_admin_token(app: &axum::Router) -> (String, String) {
    register_admin_token(app, Some("super_admin")).await
}

/// 按 `user_type` 注册一个 admin（`auditor` / `security_admin` / `user_admin` /
/// `media_admin` 这些细粒度角色只在 `is_role_allowed` 里出现，想在线路上验证它们
/// 就得能造出对应角色的 token）。
pub async fn get_admin_token_with_role(app: &axum::Router, role: &str) -> (String, String) {
    register_admin_token(app, Some(role)).await
}

async fn register_admin_token(app: &axum::Router, user_type: Option<&str>) -> (String, String) {
    use axum::body::Body;
    use hyper::Request;
    use tower::ServiceExt;

    let username = format!("admin_{}", rand::random::<u32>());

    // Step 1: Get nonce
    let nonce_request =
        Request::builder().method("GET").uri("/_synapse/admin/v1/register/nonce").body(Body::empty()).unwrap();

    let nonce_response = app.clone().oneshot(with_local_connect_info(nonce_request)).await.unwrap();
    let nonce_body = axum::body::to_bytes(nonce_response.into_body(), 1024).await.unwrap();
    let nonce_json: serde_json::Value = serde_json::from_slice(&nonce_body).unwrap();
    let nonce = nonce_json["nonce"].as_str().unwrap();

    // Step 2: Calculate HMAC
    let shared_secret =
        std::env::var("REGISTRATION_SHARED_SECRET").unwrap_or_else(|_| "test_shared_secret".to_string());

    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    type HmacSha256 = Hmac<Sha256>;

    let mut message = Vec::new();
    message.extend(nonce.as_bytes());
    message.push(b'\x00');
    message.extend(username.as_bytes());
    message.push(b'\x00');
    message.extend("AdminTest@123".as_bytes());
    message.push(b'\x00');
    message.extend(b"admin\x00\x00\x00");
    if let Some(user_type) = user_type {
        message.push(b'\x00');
        message.extend(user_type.as_bytes());
    }

    let mut mac = HmacSha256::new_from_slice(shared_secret.as_bytes()).unwrap();
    mac.update(&message);
    let mac_result = mac.finalize();
    let mac_hex = hex::encode(mac_result.into_bytes());

    // Step 3: Register admin user
    let register_request = Request::builder()
        .method("POST")
        .uri("/_synapse/admin/v1/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "nonce": nonce,
                "username": &username,
                "password": "AdminTest@123",
                "admin": true,
                "user_type": user_type,
                "mac": mac_hex
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(with_local_connect_info(register_request)).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "admin registration failed with status {}: {}",
        status,
        String::from_utf8_lossy(&body)
    );
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let token = json["access_token"].as_str().unwrap().to_string();
    (token, username)
}

pub async fn create_test_user(app: &axum::Router) -> String {
    use axum::body::Body;
    use hyper::Request;
    use tower::ServiceExt;
    use uuid::Uuid;

    let suffix = Uuid::new_v4().simple().to_string();

    let request = Request::builder()
        .method("POST")
        .uri("/_matrix/client/v3/register")
        .header("Content-Type", "application/json")
        .body(Body::from(
            serde_json::json!({
                "username": format!("user_{}", suffix),
                "password": "UserTest@123",
                "device_id": format!("DEV{}", &suffix[..12]),
                "auth": { "type": "m.login.dummy" }
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(with_local_connect_info(request)).await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(
        status,
        axum::http::StatusCode::OK,
        "test user registration failed with status {}: {}",
        status,
        String::from_utf8_lossy(&body)
    );
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    json["access_token"].as_str().unwrap().to_string()
}

// ---------------------------------------------------------------------------
// Parent-row seeding for storage-layer fixtures
// ---------------------------------------------------------------------------
//
// The storage tests in `*_storage_tests_migrated.rs` drive `synapse-storage`
// directly with hand-written `(user_id, device_id, room_id)` values. Those layers sit
// under real foreign keys (`fk_devices_user`, `fk_access_tokens_device`,
// `fk_events_room`, `fk_event_relations_room`, ...), so a fixture that writes a child
// row without its parent fails with SQLSTATE 23503 — 277 such violations across the
// suite before these helpers existed. The tests only ever *appeared* to pass because
// the suite used to skip DB setup entirely (see commit 758003dc).
//
// The helpers are idempotent (`ON CONFLICT DO NOTHING`) and deliberately minimal: they
// seed exactly the NOT NULL columns the schema requires and nothing else, so tests
// cannot accidentally depend on fixture detail they did not ask for.

/// Insert `user_id` into `users` unless it is already there.
pub async fn ensure_test_user(pool: &sqlx::PgPool, user_id: &str) {
    let username = user_id.trim_start_matches('@').split(':').next().unwrap_or(user_id);
    sqlx::query(
        "INSERT INTO users (user_id, username, created_ts, is_admin, is_guest, is_deactivated, is_shadow_banned)
         VALUES ($1, $2, $3, FALSE, FALSE, FALSE, FALSE)
         ON CONFLICT (user_id) DO NOTHING",
    )
    .bind(user_id)
    .bind(username)
    .bind(chrono::Utc::now().timestamp())
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("failed to seed test user {user_id}: {e}"));
}

/// Insert `room_id` into `rooms` unless it is already there.
pub async fn ensure_test_room(pool: &sqlx::PgPool, room_id: &str) {
    sqlx::query(
        "INSERT INTO rooms (room_id, created_ts, creator, room_version, is_public)
         VALUES ($1, $2, $3, $4, FALSE)
         ON CONFLICT (room_id) DO NOTHING",
    )
    .bind(room_id)
    .bind(chrono::Utc::now().timestamp())
    .bind("@fixture:localhost")
    .bind("10")
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("failed to seed test room {room_id}: {e}"));
}

/// Insert `room_id` **and its resolved current state**, unless already there.
///
/// [`ensure_test_room`] seeds only the `rooms` row. That is enough for storage
/// tests that just count rows, but any path that builds `auth_events` reads the
/// current state, and since A4/A1 `get_state_events` is **fail-closed** for a
/// room with no `state_groups` record (deriving the state from
/// `origin_server_ts` can name the losing branch of a conflict). A real server
/// seeds that record on the room's first state event, so this helper reproduces
/// the same shape: a synthetic `m.room.create` / `m.room.member` (join) /
/// `m.room.power_levels` triple plus the `state_groups` + `state_group_state`
/// rows that make it resolvable.
///
/// Deliberately seeds **no** `m.room.history_visibility`: a room without it
/// resolves to `shared`, which is what the visibility-agnostic suites assume.
/// `member` is the user seeded as joined (and named as the create event's
/// `creator`); pass the user the test sends as, so `select_auth_events` finds
/// its `m.room.member`.
pub async fn ensure_test_room_with_state(pool: &sqlx::PgPool, room_id: &str, member: &str) {
    ensure_test_room(pool, room_id).await;

    // Idempotent: the test schemas are truncated between runs, but a single
    // test may seed the same room twice.
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id FROM state_groups WHERE room_id = $1 ORDER BY id DESC LIMIT 1")
            .bind(room_id)
            .fetch_optional(pool)
            .await
            .unwrap_or_else(|e| panic!("failed to look up the state group of {room_id}: {e}"));
    if existing.is_some() {
        return;
    }

    let now = chrono::Utc::now().timestamp_millis();
    let suffix = room_id.trim_start_matches('!').replace(':', "_");
    let states = [
        ("m.room.create", "", serde_json::json!({"creator": member, "room_version": "10"})),
        ("m.room.member", member, serde_json::json!({"membership": "join"})),
        (
            "m.room.power_levels",
            "",
            serde_json::json!({
                "users": { (member): 100 },
                "users_default": 0,
                "events_default": 0,
                "state_default": 50,
                "ban": 50,
                "kick": 50,
                "redact": 50,
                "invite": 0,
            }),
        ),
    ];

    let mut state_entries: Vec<(String, String, String)> = Vec::with_capacity(states.len());
    for (index, (event_type, state_key, content)) in states.iter().enumerate() {
        // Shape required by `ck_events_event_id_format`: `$<opaque>:<server>`.
        let event_id = format!("$fixture_{suffix}_{index}:localhost");
        sqlx::query(
            "INSERT INTO events (event_id, room_id, sender, event_type, content, origin_server_ts, state_key, is_redacted)
             VALUES ($1, $2, $3, $4, $5, $6, $7, FALSE)
             ON CONFLICT (event_id) DO NOTHING",
        )
        .bind(&event_id)
        .bind(room_id)
        .bind(member)
        .bind(event_type)
        .bind(content)
        .bind(now)
        .bind(state_key)
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("failed to seed state event {event_type} of {room_id}: {e}"));
        state_entries.push((event_type.to_string(), state_key.to_string(), event_id));
    }

    // The record's `event_id` is the room's create event, matching the write
    // path's seeding (`synapse_services::room::state_resolution`).
    let state_group_id: i64 = sqlx::query_scalar(
        "INSERT INTO state_groups (room_id, event_id, state_hash, created_ts)
         VALUES ($1, $2, $3, $4)
         RETURNING id",
    )
    .bind(room_id)
    .bind(&state_entries[0].2)
    .bind(format!("fixture-{suffix}"))
    .bind(now)
    .fetch_one(pool)
    .await
    .unwrap_or_else(|e| panic!("failed to seed the state group of {room_id}: {e}"));

    for (event_type, state_key, event_id) in &state_entries {
        sqlx::query(
            "INSERT INTO state_group_state (state_group_id, event_type, state_key, event_id)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (state_group_id, event_type, state_key) DO NOTHING",
        )
        .bind(state_group_id)
        .bind(event_type)
        .bind(state_key)
        .bind(event_id)
        .execute(pool)
        .await
        .unwrap_or_else(|e| panic!("failed to seed the state group state of {room_id}: {e}"));
    }
}

/// Insert `device_id` (owned by `user_id`) into `devices`, seeding the user first.
pub async fn ensure_test_device(pool: &sqlx::PgPool, user_id: &str, device_id: &str) {
    ensure_test_user(pool, user_id).await;
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO devices (device_id, user_id, display_name, created_ts, first_seen_ts, last_seen_ts)
         VALUES ($1, $2, NULL, $3, $3, $3)
         ON CONFLICT (user_id, device_id) DO NOTHING",
    )
    .bind(device_id)
    .bind(user_id)
    .bind(now)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("failed to seed test device {device_id}: {e}"));
}
