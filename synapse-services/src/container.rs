use crate::account::UserService;
use crate::auth::*;
use synapse_cache::*;
use synapse_common::config::Config;
use synapse_common::metrics::MetricsCollector;

#[cfg(feature = "burn-after-read")]
use crate::worker::topology_validator;

use std::sync::Arc;
use synapse_common::server_metrics::ServerMetrics;
use synapse_common::task_queue::RedisTaskQueue;
use synapse_storage::*;

use crate::wiring;

/// Phase 2/3 装配（ARC-07：从本文件拆出，见模块文档）。
mod assembly;

/// Bundled shared infrastructure passed to every sub-assembler.
/// Eliminates repeated `pool, cache, config, task_queue, metrics` params.
pub struct SharedInfra {
    /// The `pool` field.
    pub pool: Arc<sqlx::PgPool>,
    /// The `cache` field.
    pub cache: Arc<CacheManager>,
    /// The `config` field.
    pub config: Config,
    /// The `task_queue` field.
    pub task_queue: Option<Arc<RedisTaskQueue>>,
    /// The `metrics` field.
    pub metrics: Arc<MetricsCollector>,
}

/// The `ServiceContainer` struct.
#[derive(Clone)]
pub struct ServiceContainer {
    // Domain assemblies
    /// The `e2ee` field.
    pub e2ee: wiring::E2eeServices,
    /// The `rooms` field.
    pub rooms: wiring::RoomSyncServices,
    /// The `federation` field.
    pub federation: wiring::FederationServices,
    /// The `admin` field.
    pub admin: wiring::AdminServices,

    // Cross-cutting service groups
    /// The `core` field.
    pub core: wiring::CoreServices,
    /// The `account` field.
    pub account: wiring::AccountServices,
    /// The `extensions` field.
    pub extensions: wiring::ExtensionServices,

    /// Cancels all background service loops on graceful shutdown.
    pub shutdown_token: tokio_util::sync::CancellationToken,
}

// =============================================================================
// Phase outputs (private — intermediate state between assembly phases)
// =============================================================================

/// Phase 1 output: shared infrastructure available to all downstream phases.
struct InfraPhase {
    infra: SharedInfra,
    server_metrics: Arc<ServerMetrics>,
    ui_auth_session_timeout: i64,
    /// Created here so it can be threaded into background loops (e.g. the AS
    /// scheduler) started during Phase 3, and shared with the container field.
    shutdown_token: tokio_util::sync::CancellationToken,
}

/// Phase 2 output: auth service + core storages needed by domain assemblies.
pub(crate) struct StoragePhase {
    validator: Arc<synapse_common::validation::Validator>,
    token_auth: Arc<dyn TokenAuth>,
    pub(crate) credential_auth: Arc<dyn CredentialAuth>,
    room_auth: Arc<dyn RoomAuth>,
    user_storage: Arc<dyn UserStore>,
    pub(crate) user_service: Arc<UserService>,
    /// MSC4204: Member storage for profile update notification.
    member_storage: Arc<dyn synapse_storage::membership::MemberStoreApi>,
    device_storage: Arc<dyn synapse_storage::device::DeviceListStoreApi>,
    threepid_storage: Arc<dyn ThreepidStoreApi>,
    presence_storage: Arc<dyn synapse_storage::presence::PresenceStoreApi>,
    presence_service: Arc<crate::presence_service::PresenceService>,
    qr_login_storage: Arc<synapse_storage::qr_login::QrLoginStorage>,
    /// Built here, not in the account phase, because the rooms phase (which is
    /// assembled first) needs the same `Arc` as its invite enforcement gate.
    /// One instance, so the admin routes and the enforcement path cannot read
    /// different list state.
    invite_blocklist_service: Arc<crate::invite_blocklist_service::InviteBlocklistService>,
    sticky_event_storage: Arc<synapse_storage::sticky_event::StickyEventStorage>,
    /// The concrete auth service, kept so Phase 3 can late-bind the device-key
    /// purger onto the same instance the route layer already holds (B-4).
    auth_concrete: Arc<AuthService>,
}

/// Phase 3 output: domain assemblies + media service.
struct DomainPhase {
    e2ee: wiring::E2eeServices,
    rooms: wiring::RoomSyncServices,
    admin: wiring::AdminServices,
    federation: wiring::FederationServices,
    core: wiring::CoreServices,
    media_domain_service: Arc<crate::media::MediaDomainService>,
    /// T04: Event broadcaster for federation outbound EDU broadcast.
    event_broadcaster: Arc<synapse_federation::event_broadcaster::EventBroadcaster>,
}

// =============================================================================
// ServiceContainer — phased assembly
// =============================================================================
//
// The constructor is split into explicit phases to make the dependency
// graph legible:
//
//   Phase 1: Infrastructure     — metrics, SharedInfra bundle
//   Phase 2: Storage layer       — auth + 8 core storages
//   Phase 3: Domain assemblies   — linearized DAG:
//              e2ee → admin → federation → member_storage → event_broadcaster
//              → rooms → core → media
//   Phase 4: Extensions + Final  — extensions, account services, container assembly
//   Phase 5: Side effects        — burn-after-read processor startup
//
// The 4 services RoomService depends on (EventBroadcaster,
// ApplicationServiceManager, KeyRotationManager, FederationClient) are built
// before RoomService and injected directly through RoomServiceConfig. There is
// no post-construction wiring: the dependency graph is a DAG, so linear
// construction suffices.

impl ServiceContainer {
    /// Returns a cloned handle to the underlying PostgreSQL connection pool.
    pub fn database_pool(&self) -> Arc<sqlx::PgPool> {
        self.account.user_storage.pool().clone()
    }

    /// Assemble the whole service graph.
    ///
    /// Fallible because a server that cannot derive a server-side megolm at-rest
    /// key must fail startup with the operator-facing message rather than panic
    /// deep inside the wiring (sweep, follow-up doc §1.6).
    pub async fn new(
        pool: &Arc<sqlx::PgPool>,
        cache: Arc<CacheManager>,
        config: Config,
        task_queue: Option<Arc<RedisTaskQueue>>,
    ) -> Result<Self, String> {
        // Phase 1: Build shared infrastructure
        let infra_phase = Self::build_infrastructure(pool, cache, config, task_queue)?;

        // Phase 2: Build auth service + core storage layer
        let storage_phase = Self::build_storage_layer(
            pool,
            &infra_phase.infra.cache,
            &infra_phase.infra.metrics,
            &infra_phase.infra.config,
        );

        // Phase 3: Build domain assemblies (linearized DAG)
        let domain_phase = Self::build_domains(&infra_phase, &storage_phase).await?;

        // Phase 4: Build extensions + account services + assemble container
        let container = Self::build_container(&infra_phase, &storage_phase, domain_phase);

        // Phase 5: Post-construction side effects (burn-after-read processor, HTTP push retry)
        container.rebind_rtc_participant_tracker();
        Self::start_burn_after_read_processor(&container, &infra_phase.infra.config).await;
        crate::push::retry_worker::start(&container, &infra_phase.infra.config.worker);
        crate::room::federation_broadcast_retry::start(&container, &infra_phase.infra.config.worker);

        Ok(container)
    }

    // -------------------------------------------------------------------------
    // Phase 1: Infrastructure
    // -------------------------------------------------------------------------

    /// Surface security-relevant configuration footguns in the boot logs.
    ///
    /// - MED-13: the content scanner is disabled by default, which means uploads
    ///   are a pass-through with no AV scanning and no quarantine fallback.
    /// - MED-30: `federation.skip_ssrf_check` disables the SSRF IP blacklist for
    ///   federation fetches; it exists only as an operator escape hatch.
    fn warn_on_unsafe_defaults(config: &Config) {
        if !config.content_scanner.enabled {
            ::tracing::warn!(
                "Content scanning (content_scanner.enabled) is disabled: uploads are NOT scanned for malware \
                 and there is no AV fallback. Enable ClamAV/webhook scanning for untrusted media deployments."
            );
        }
        if config.federation.skip_ssrf_check {
            ::tracing::warn!(
                "federation.skip_ssrf_check=true: the SSRF IP blacklist is DISABLED for federation. \
                 This allows federation requests to loopback/link-local/private addresses and is unsafe \
                 for internet-exposed deployments; keep it false unless you fully control all peers."
            );
        }
    }

    fn build_infrastructure(
        pool: &Arc<sqlx::PgPool>,
        cache: Arc<CacheManager>,
        config: Config,
        task_queue: Option<Arc<RedisTaskQueue>>,
    ) -> Result<InfraPhase, String> {
        Self::warn_on_unsafe_defaults(&config);
        // 解析并发布 auth_secrets 密钥环（邮箱 token HMAC / 密码 pepper）；失败即拒绝启动。
        synapse_common::auth_secrets_runtime::initialize_from_config(&config.auth_secrets)
            .map_err(|error| format!("auth_secrets runtime initialization failed: {error}"))?;
        let ui_auth_session_timeout = config.security.ui_auth_session_timeout;

        let metrics = Arc::new(MetricsCollector::new());
        synapse_common::error::init_error_metrics(metrics.clone());
        let server_metrics = Arc::new(ServerMetrics::new(metrics.clone()));
        // Publish the handle for the two code paths that cannot take a container
        // dependency: the `sqlx::query` tracing layer (db_query_duration_ms) and
        // `From<sqlx::Error> for ApiError` (db_query_errors).
        synapse_common::server_metrics::install_global_server_metrics(server_metrics.clone());

        // P1-02: bound Argon2 verification concurrency for the login path. Without
        // this the login flow spawns an unbounded number of blocking Argon2
        // computations, so a burst of concurrent logins saturates every CPU core
        // (observed 202% on a 2-core container → login P95 ≈ 2.3s). The pool caps
        // in-flight hashes at roughly one per available core and queues the rest.
        synapse_common::password_hash_pool::PasswordHashPool::initialize_global_with_metrics(
            synapse_common::password_hash_pool::production_pool_config(),
            synapse_common::argon2_config::Argon2Config::from(&config.security),
            &metrics,
        );

        let infra = SharedInfra { pool: pool.clone(), cache, config, task_queue, metrics };

        let shutdown_token = tokio_util::sync::CancellationToken::new();

        Ok(InfraPhase { infra, server_metrics, ui_auth_session_timeout, shutdown_token })
    }

    // -------------------------------------------------------------------------
    // Phase 4: Extensions + Account + Container assembly
    // -------------------------------------------------------------------------

    fn build_container(infra: &InfraPhase, storage: &StoragePhase, domains: DomainPhase) -> Self {
        let DomainPhase { e2ee, rooms, admin, federation, core, media_domain_service, event_broadcaster } = domains;

        // T04: Wire federation event broadcaster into presence_service for outbound presence EDU broadcast
        storage
            .presence_service
            .set_event_broadcaster(event_broadcaster.clone(), infra.infra.config.server.get_server_name().to_string());

        // MSC4262: Wire federation event broadcaster into user_service for outbound
        // profile_update EDU broadcast on local profile changes.
        storage
            .user_service
            .set_federation_broadcaster(event_broadcaster, infra.infra.config.server.get_server_name().to_string());

        // Extensions — needs most domains + storage
        let extensions = wiring::ExtensionServices::new(wiring::ExtensionServicesDeps {
            infra: &infra.infra,
            rooms: &rooms,
            user_storage: &storage.user_storage,
            threepid_storage: storage.threepid_storage.clone(),
            presence_storage: &storage.presence_storage,
            federation: &federation,
            media_service: &core.media_service,
            media_domain_service: &media_domain_service,
            ui_auth_session_timeout: infra.ui_auth_session_timeout,
            user_service: storage.user_service.clone(),
        });

        // Account identity service (cfg-gated — privacy-ext adds a privacy store dep)
        #[cfg(feature = "privacy-ext")]
        let account_identity_service = Arc::new(crate::account_identity_service::AccountIdentityService::new(
            storage.user_service.clone(),
            storage.threepid_storage.clone(),
            Arc::new(synapse_storage::privacy::PrivacyStorage::new(infra.infra.pool.clone())),
        ));
        #[cfg(not(feature = "privacy-ext"))]
        let account_identity_service = Arc::new(crate::account_identity_service::AccountIdentityService::new(
            storage.user_service.clone(),
            storage.threepid_storage.clone(),
        ));

        let account_device_list_service =
            Arc::new(crate::account_device_list_service::AccountDeviceListService::new(storage.device_storage.clone()));

        // Account deactivation pipeline: assembled **here** because it needs `rooms`
        // (membership), `admin` (MSC4140) and the storage phase (credential auth) at
        // once; `RegistrationService` is built in core, before rooms and admin exist.
        let account_deactivation_service =
            Arc::new(crate::account_deactivation_service::AccountDeactivationService::new(
                storage.credential_auth.clone(),
                rooms.room_service.clone(),
                admin.modules.delayed_event_service.clone(),
                Arc::new(synapse_storage::push::PushStorage::new(infra.infra.pool.clone()))
                    as Arc<dyn synapse_storage::push::PushStoreApi>,
                Arc::new(crate::account_deactivation_service::StorageUserDataPurger::new(
                    &infra.infra.pool,
                    infra.infra.cache.clone(),
                )) as Arc<dyn crate::account_deactivation_service::UserDataPurger>,
                Arc::new(synapse_storage::user_deactivation::UserDeactivationStorage::new(infra.infra.pool.clone()))
                    as Arc<dyn crate::account_deactivation_service::PendingDeactivations>,
                // Parting writes leave events from a tick: events writer only.
                crate::worker::write_streams::owns_events_dispatch(&infra.infra.config.worker),
            ));

        Self {
            e2ee,
            rooms,
            federation,
            admin,
            core,
            account: wiring::AccountServices::new(wiring::AccountServicesDeps {
                pool: infra.infra.pool.clone(),
                user_storage: storage.user_storage.clone(),
                device_storage: storage.device_storage.clone(),
                threepid_storage: storage.threepid_storage.clone(),
                presence_storage: storage.presence_storage.clone(),
                presence_service: storage.presence_service.clone(),
                qr_login_storage: storage.qr_login_storage.clone(),
                invite_blocklist_service: storage.invite_blocklist_service.clone(),
                sticky_event_storage: storage.sticky_event_storage.clone(),
                account_device_list_service,
                account_identity_service,
                user_service: storage.user_service.clone(),
                account_deactivation_service,
            }),
            extensions,
            shutdown_token: infra.shutdown_token.clone(),
        }
    }

    // -------------------------------------------------------------------------
    // Phase 5: Post-construction side effects
    // -------------------------------------------------------------------------

    /// 仅在维护属主且拥有 events 写流的实例上启动（B9），且特性开关开启。
    #[cfg(feature = "burn-after-read")]
    async fn start_burn_after_read_processor(container: &Self, config: &Config) {
        let rollout = container.extensions.burn_after_read.rollout_config(); // 已合并读 server + experimental
        let run_burn_processor = topology_validator::should_run_global_maintenance(&config.worker)
            && crate::worker::write_streams::owns_events_dispatch(&config.worker);
        let current_worker_type = topology_validator::current_instance_worker_type(&config.worker);
        let maintenance_owner = topology_validator::global_maintenance_owner(&config.worker);

        if run_burn_processor && rollout.processor_enabled {
            container.extensions.burn_after_read.clone().recover_pending_burns().await;
            let burn_processor = container.extensions.burn_after_read.clone();
            drop(burn_processor.start_burn_processor(container.shutdown_token.clone()).await);
        } else {
            ::tracing::info!(
                worker_type = current_worker_type.as_str(),
                maintenance_owner = maintenance_owner.as_str(),
                processor_enabled = rollout.processor_enabled,
                "Skipping burn-after-read processor startup on this worker instance"
            );
        }
    }

    // reason: 该 feature 关闭分支为空实现，但 feature 开启分支是 async；调用点统一 .await，去掉 async 会破坏另一构建
    #[allow(clippy::unused_async)]
    #[cfg(not(feature = "burn-after-read"))]
    async fn start_burn_after_read_processor(_container: &Self, _config: &Config) {
        // No-op when burn-after-read feature is disabled.
    }

    // -------------------------------------------------------------------------
    // Accessors
    // -------------------------------------------------------------------------

    /// See [`voip_service`].
    pub fn voip_service(&self) -> &Arc<crate::rtc::RtcInfraService> {
        &self.extensions.rtc_domain_service.infra
    }

    /// 把 RTC 运行时挂到成员服务的离开路径上（MSC4195 §5.2.9：离开即从 SFU 摘除）。
    ///
    /// `RtcInfraService` 在 extensions 阶段才构造，晚于 `RoomService` —— 只能构造完
    /// 再注入。集成测试重建 `RtcInfraService`（换成指向 wiremock 的 transport）之后
    /// 必须重新调用本方法，否则离开路径仍指向旧的那份。
    pub fn rebind_rtc_participant_tracker(&self) {
        self.rooms.room_service.membership.set_rtc_tracker(Arc::clone(self.voip_service()));
    }

    // -------------------------------------------------------------------------
    // Test constructors
    // -------------------------------------------------------------------------

    /// See [`new_test`].
    #[cfg(any(test, feature = "test-utils"))]
    pub async fn new_test() -> Self {
        drop(synapse_common::argon2_config::Argon2Config::initialize_global_owasp(
            synapse_common::argon2_config::Argon2Config::default(),
        ));
        // 这里曾有一个"预制备池队列"（`take_prepared_test_pool().unwrap_or_else(…)`），
        // 但那个队列**从来没有被填过**：`enqueue_prepared_test_pool` 在全仓没有调用者，
        // 因此它恒返回 `None`、只是把创建逻辑包了一层（2026-09-21 审计确认后删除，
        // 同一份死代码在 synapse-services / synapse-storage / synapse-test-utils 三处）。
        let pool = {
            let db_url = std::env::var("TEST_DATABASE_URL")
                .or_else(|_| std::env::var("DATABASE_URL"))
                .unwrap_or_else(|_| crate::test_config::test_database_url());
            // reason: 测试构造器：拿不到测试 pool 即环境错误，应直接 panic（生产路径 `new` 返回 `Result`）
            #[allow(clippy::expect_used)]
            Arc::new(
                sqlx::postgres::PgPoolOptions::new()
                    .max_connections(crate::test_utils::configured_test_pool_max_connections())
                    .min_connections(crate::test_utils::configured_test_pool_min_connections())
                    .acquire_timeout(crate::test_utils::configured_test_pool_acquire_timeout())
                    .idle_timeout(Some(crate::test_utils::configured_test_pool_idle_timeout()))
                    .max_lifetime(Some(crate::test_utils::configured_test_pool_max_lifetime()))
                    .connect_lazy(&db_url)
                    .expect("Failed to create test database pool"),
            )
        };
        Self::new_test_with_pool(pool).await
    }

    /// See [`new_test_with_pool`].
    #[cfg(any(test, feature = "test-utils"))]
    // reason: 测试构造器：夹具配置本不该失败，失败即测试 bug（生产路径 `new` 返回 `Result`）
    #[allow(clippy::expect_used)]
    pub async fn new_test_with_pool(pool: Arc<sqlx::PgPool>) -> Self {
        let cache = Arc::new(CacheManager::new(&CacheConfig::default()));
        let config = crate::test_config::build_test_config();
        // Test helper: a fixture whose config cannot produce a container is a test
        // bug, so failing loudly here is correct (the real `new` returns `Result`).
        Self::new(&pool, cache, config, None).await.expect("test service container")
    }

    /// See [`new_test_with_pool_and_cache`].
    #[cfg(any(test, feature = "test-utils"))]
    // reason: 测试构造器：夹具配置本不该失败，失败即测试 bug（生产路径 `new` 返回 `Result`）
    #[allow(clippy::expect_used)]
    pub async fn new_test_with_pool_and_cache(pool: Arc<sqlx::PgPool>, cache: Arc<CacheManager>) -> Self {
        let config = crate::test_config::build_test_config();
        Self::new(&pool, cache, config, None).await.expect("test service container")
    }

    /// 测试构造器：允许在**接线前**替换整份 `Config`。
    ///
    /// `new_test_with_pool_and_cache` 固定用 `build_test_config()`，而部分子系统在接线阶段
    /// 就把配置 clone 进服务（如 `SamlService::new(Arc::new(config.saml.clone()))`），
    /// 构造完成后再改 `core.config` 对它们无效（`content_scanner` 之所以能那样改，是因为它
    /// 每次请求都读容器配置）。要开关这类子系统只能走本入口。
    #[cfg(any(test, feature = "test-utils"))]
    // reason: 测试构造器：夹具配置本不该失败，失败即测试 bug（生产路径 `new` 返回 `Result`）
    #[allow(clippy::expect_used)]
    pub async fn new_test_with_pool_and_cache_and_config(
        pool: Arc<sqlx::PgPool>,
        cache: Arc<CacheManager>,
        config: Config,
    ) -> Self {
        Self::new(&pool, cache, config, None).await.expect("test service container")
    }
}
