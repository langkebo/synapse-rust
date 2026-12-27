//! Admin assembly — decomposed into 5 domain sub-structs.

use std::sync::Arc;

use synapse_cache::CacheManager;
use synapse_common::config::worker::WorkerLoadBalancingConfig;
use synapse_common::config::Config;
use synapse_common::metrics::MetricsCollector;
use synapse_common::task_queue::RedisTaskQueue;
use synapse_storage::*;

use crate::account::UserService;
use crate::auth::{CredentialAuth, RoomAuth, TokenAuth};
use crate::worker::topology_validator::{
    current_instance_worker_type, global_maintenance_owner, should_run_global_maintenance,
};
use synapse_storage::email_verification::EmailVerificationStorage;

mod models;

pub use models::{
    AdminFederationServices, AdminMediaServices, AdminModuleServices, AdminSecurityServices, AdminServices,
    AdminUserServices,
};

/// Attach the load balancer to `manager` when the configuration asks for it (W-C).
///
/// Kept as a free function so the wiring decision is unit-testable without
/// building the whole admin container: asserting "the switch actually reaches
/// the manager" otherwise needs a database and a full service graph.
///
/// `enabled: false` (the default) leaves the manager exactly as constructed, so
/// worker selection is byte-for-byte what it was before load balancing existed.
pub fn apply_load_balancing(manager: &mut crate::worker::WorkerManager, config: &WorkerLoadBalancingConfig) {
    if !config.enabled {
        return;
    }
    manager.enable_load_balancer(config.strategy.into());
    ::tracing::info!(
        strategy = ?config.strategy,
        "Worker load balancing enabled: task dispatch uses the configured strategy over live workers"
    );
}

impl AdminServices {
    /// See [`new`].
    // reason: `new` 是依赖注入构造器：参数就是该类型的全部依赖，改 builder 只是把同一份列表挪到另一处
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        pool: &Arc<sqlx::PgPool>,
        cache: &Arc<CacheManager>,
        config: &Config,
        task_queue: &Option<Arc<RedisTaskQueue>>,
        metrics: &Arc<MetricsCollector>,
        server_metrics: &Arc<synapse_common::server_metrics::ServerMetrics>,
        token_auth: &Arc<dyn TokenAuth>,
        credential_auth: &Arc<dyn CredentialAuth>,
        _room_auth: &Arc<dyn RoomAuth>,
        user_storage: &Arc<dyn UserStore>,
        user_service: Arc<UserService>,
        shutdown_token: &tokio_util::sync::CancellationToken,
    ) -> Self {
        let admin_registration_service = crate::admin_registration_service::AdminRegistrationService::new(
            token_auth.clone(),
            credential_auth.clone(),
            config.server.name.clone(),
            config.admin_registration.clone(),
            user_storage.clone(),
            cache.clone(),
            metrics.clone(),
        );

        let email_verification_storage: Arc<synapse_storage::email_verification::EmailVerificationStorage> =
            Arc::new(EmailVerificationStorage::new(pool));
        let email_verification_service =
            Arc::new(crate::email_verification_service::EmailVerificationService::new(email_verification_storage));
        let audit_storage: Arc<dyn synapse_storage::audit::AuditEventStoreApi> =
            Arc::new(synapse_storage::audit::AuditEventStorage::new(pool));
        let admin_audit_service = Arc::new(crate::admin_audit_service::AdminAuditService::new(audit_storage.clone()));

        let feature_flag_storage: Arc<synapse_storage::feature_flags::FeatureFlagStorage> =
            Arc::new(synapse_storage::feature_flags::FeatureFlagStorage::new(pool, cache.clone()));
        let feature_flag_service = Arc::new(crate::feature_flag_service::FeatureFlagService::new(
            feature_flag_storage.clone(),
            admin_audit_service.clone(),
        ));

        let e2ee_audit_service = Arc::new(crate::e2ee_audit::E2eeAuditService::new(pool.clone()));
        let event_report_storage: Arc<synapse_storage::event_report::EventReportStorage> =
            Arc::new(synapse_storage::event_report::EventReportStorage::new(pool));
        let event_report_service =
            Arc::new(crate::event_report_service::EventReportService::new(event_report_storage.clone()));

        // MSC4140 — Cancellable delayed events storage.
        let delayed_event_storage: Arc<dyn synapse_storage::delayed_events::DelayedEventStorageApi> =
            Arc::new(synapse_storage::delayed_events::DelayedEventStorage::new(pool.clone()));
        let delayed_event_service =
            Arc::new(crate::delayed_event_service::DelayedEventService::new(delayed_event_storage.clone()));
        let background_update_storage: Arc<dyn synapse_storage::background_update::BackgroundUpdateStoreApi> =
            Arc::new(synapse_storage::background_update::BackgroundUpdateStorage::new(pool));
        let background_update_service = Arc::new(
            crate::background_update_service::BackgroundUpdateService::new(background_update_storage.clone())
                .with_lock_retry_config(config.worker.lock_max_retries, config.worker.lock_max_retry_interval_ms),
        );

        let module_storage: Arc<synapse_storage::module::ModuleStorage> =
            Arc::new(synapse_storage::module::ModuleStorage::new(pool));
        let module_service = Arc::new(crate::module_service::ModuleService::new(
            module_storage.clone(),
            cache.clone(),
            std::time::Duration::from_millis(config.third_party_rules.rule_timeout_ms),
        ));
        // Wire `third_party_rules` config into the admission gate at startup. This
        // `Arc<ModuleService>` is the same instance later injected as the
        // `EventAdmissionGate` for event writes, so registration and enforcement
        // share one registry and `has_event_rules()` is truthful from boot.
        module_service.register_configured_third_party_rules(&config.third_party_rules).await;
        let account_validity_service =
            Arc::new(crate::module_service::AccountValidityService::new(module_storage.clone()));

        let retention_storage: Arc<synapse_storage::retention::RetentionStorage> =
            Arc::new(synapse_storage::retention::RetentionStorage::new(pool));
        let chunked_upload_storage: Arc<synapse_storage::media::chunked_upload::ChunkedUploadStorage> =
            Arc::new(synapse_storage::media::ChunkedUploadStorage::new(pool));
        let retention_service = Arc::new(crate::retention_service::RetentionService::new(
            retention_storage.clone(),
            chunked_upload_storage.clone(),
            metrics,
            audit_storage.clone(),
        ));
        let archive_config = &config.retention.archive;
        let event_archive_sink: Arc<dyn crate::event_archive_service::ArchiveSink> = match archive_config.backend {
            synapse_common::config::ArchiveBackend::Local => {
                Arc::new(crate::event_archive_service::LocalDirSink::new(&archive_config.local_dir))
            }
            synapse_common::config::ArchiveBackend::S3 => {
                match crate::event_archive_service::s3_sink::S3Sink::new(&archive_config.s3) {
                    Ok(sink) => Arc::new(sink),
                    Err(error) => {
                        tracing::error!(
                            %error,
                            "ARCH-04 archive.s3 configuration is invalid; archive writes fail closed"
                        );
                        Arc::new(crate::event_archive_service::UnavailableSink::new(error.to_string()))
                    }
                }
            }
        };
        let event_archive_service = Arc::new(crate::event_archive_service::EventArchiveService::new(
            Arc::new(synapse_storage::archive::EventArchiveStorage::new(pool)),
            retention_storage.clone(),
            event_archive_sink,
            metrics,
        ));

        let refresh_token_storage: Arc<dyn synapse_storage::refresh_token::RefreshTokenStoreApi> =
            Arc::new(synapse_storage::refresh_token::RefreshTokenStorage::new(pool));
        let refresh_token_service = Arc::new(crate::refresh_token_service::RefreshTokenService::new(
            refresh_token_storage.clone(),
            config.refresh_token_lifetime_seconds().saturating_mul(1000),
        ));

        let registration_token_storage: Arc<synapse_storage::registration_token::RegistrationTokenStorage> =
            Arc::new(synapse_storage::registration_token::RegistrationTokenStorage::new(pool));
        let registration_token_service = Arc::new(crate::registration_token_service::RegistrationTokenService::new(
            registration_token_storage.clone(),
        ));

        let captcha_storage: Arc<synapse_storage::captcha::CaptchaStorage> =
            Arc::new(synapse_storage::captcha::CaptchaStorage::new(pool));
        let captcha_service = Arc::new(crate::captcha_service::CaptchaService::with_sms_config(
            captcha_storage.clone(),
            task_queue.clone(),
            config.smtp.enabled,
            &config.sms,
        ));

        let federation_blacklist_storage: Arc<synapse_storage::federation_blacklist::FederationBlacklistStorage> =
            Arc::new(synapse_storage::federation_blacklist::FederationBlacklistStorage::new(pool));
        let federation_blacklist_service = Arc::new(
            crate::federation_blacklist_service::FederationBlacklistService::new(federation_blacklist_storage.clone()),
        );
        let admin_federation_storage: Arc<synapse_storage::admin_federation::AdminFederationStorage> =
            Arc::new(synapse_storage::admin_federation::AdminFederationStorage::new(pool));
        let admin_federation_service = Arc::new(crate::admin_federation_service::AdminFederationService::new(
            admin_federation_storage,
            federation_blacklist_storage.clone(),
            federation_blacklist_service.clone(),
        ));

        // P3-1: 出站联邦请求统计接线。`FederationClient::send_signed_request` 是唯一
        // 出站签名请求咽喉点，但它在 synapse-federation 里，不能反向依赖本 crate，
        // 因此通过 synapse-common 的进程级钩子把每次结果送回这里，驱动
        // `federation_access_stats` 与基于连续失败阈值的自动拉黑 —— STO-23 建了表、
        // 建了 `enable_auto_blacklist` / `auto_blacklist_threshold` /
        // `auto_blacklist_window_minutes` 三个配置键，但此前没有任何写入方。
        //
        // 钩子内 `spawn` 到当前 runtime：统计写库绝不能同步阻塞联邦请求路径。
        {
            let access_recorder = federation_blacklist_service.clone();
            let handle = tokio::runtime::Handle::current();
            synapse_common::federation_access::install_federation_access_hook(Arc::new(
                move |server_name: &str, success: bool, response_time_ms: Option<f64>| {
                    let service = access_recorder.clone();
                    let server_name = server_name.to_string();
                    handle.spawn(async move {
                        if let Err(error) = service.record_access(&server_name, success, response_time_ms).await {
                            ::tracing::debug!(server = %server_name, %error, "记录联邦访问统计失败");
                        }
                    });
                },
            ));
        }

        let push_notification_storage: Arc<synapse_storage::push_notification::PushNotificationStorage> =
            Arc::new(synapse_storage::push_notification::PushNotificationStorage::new(pool));
        let account_data_storage_for_push = Arc::new(synapse_storage::account_data::AccountDataStorage::new(pool));
        // D-68: the notification store is the producer behind the client notification
        // endpoints. Without it `notifications` has no production writer and
        // `GET /_matrix/client/v3/notifications` is structurally empty.
        let push_store: Arc<dyn synapse_storage::push::PushStoreApi> =
            Arc::new(synapse_storage::push::PushStorage::new(pool.clone()));
        let push_notification_service =
            crate::push_notification_service::PushNotificationService::new(push_notification_storage.clone())
                .with_account_data_storage(account_data_storage_for_push)
                .with_push_store(push_store)
                .with_server_metrics(server_metrics.clone());
        // A-10: consume `push.push_gateway_url` — it was parsed and validated but
        // never used to build a gateway, so `PushNotificationService::push_gateway`
        // stayed `None` for the process lifetime and every `upstream`-type push
        // failed with "upstream push provider is not initialized". Wiring it here
        // is the only place the config and the service meet.
        //
        // `validate_push_gateway_url` is re-run deliberately: the config loader
        // does not validate it, and a bad URL must degrade to "gateway disabled"
        // (pushes then fail closed with that same clear error) rather than panic
        // or be handed to the SSRF-checked sender as if it were trusted.
        let push_notification_service = match config.push.push_gateway_url.as_deref() {
            Some(url) => {
                match crate::push::gateway::validate_push_gateway_url(url, &config.push.gateway_allowlist).await {
                    Ok(_) => {
                        let gateway_config = crate::push::gateway::PushGatewayConfig {
                            allowlist: config.push.gateway_allowlist.clone(),
                            ..Default::default()
                        };
                        let gateway = Arc::new(crate::push::gateway::PushGateway::new(&gateway_config));
                        push_notification_service.with_push_gateway(gateway)
                    }
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            "push.push_gateway_url is set but invalid; upstream push delivery stays disabled"
                        );
                        push_notification_service
                    }
                }
            }
            None => push_notification_service,
        };
        // Providers are configured by rows in the `push_config` table. Without this
        // call every provider stays `None`, so `send_to_provider` can never reach
        // `send_with_retry` and no push is actually delivered.
        //
        // A config read failure must NOT abort startup (the homeserver is still
        // usable without push), but it must not be silent either: `container::new`
        // is infallible, so log loudly and leave the providers unset — delivery for
        // an enabled-but-uninitialized provider then fails closed instead of
        // reporting a fake success (see `PushNotificationService::provider_unavailable`).
        if let Err(error) = push_notification_service.initialize_providers().await {
            tracing::error!(
                %error,
                "Failed to initialize push providers from push_config; push delivery will be reported as failed"
            );
        }
        let push_notification_service = Arc::new(push_notification_service);

        let media_quota_storage: Arc<synapse_storage::media_quota::MediaQuotaStorage> =
            Arc::new(synapse_storage::media_quota::MediaQuotaStorage::new(pool));
        let media_quota_service = Arc::new(crate::media_quota_service::MediaQuotaService::new(media_quota_storage));

        let telemetry_alert_service =
            Arc::new(crate::telemetry_service::TelemetryAlertService::new(pool.clone(), config.database.max_size));

        let rendezvous_storage: Arc<dyn synapse_storage::rendezvous::RendezvousStoreApi> =
            Arc::new(synapse_storage::rendezvous::RendezvousStorage::new(pool.clone()));
        let rendezvous_service = Arc::new(crate::rendezvous_service::RendezvousService::new(
            rendezvous_storage,
            crate::msc4388_rendezvous::Msc4388Limits::from(&config.rendezvous),
        ));
        let login_token_storage: Arc<dyn synapse_storage::login_token::LoginTokenStoreApi> =
            Arc::new(synapse_storage::login_token::LoginTokenStorage::new(pool));
        let login_token_service =
            Arc::new(crate::login_token_service::LoginTokenService::new(login_token_storage.clone()));

        let app_service_storage: Arc<synapse_storage::application_service::ApplicationServiceStorage> =
            Arc::new(ApplicationServiceStorage::new(pool));
        let app_service_event_concrete = Arc::new(EventStorage::new(pool, config.server.get_server_name().to_owned()));
        let app_service_event_reader: Arc<dyn synapse_storage::event::EventReader> = app_service_event_concrete;
        // MSC2409: the manager needs a room-store seam to page `event_receipts`
        // and deliver ephemeral (receipt) EDUs to appservices.
        let app_service_room_store: Arc<dyn synapse_storage::room::RoomStoreApi> = Arc::new(RoomStorage::new(pool));
        // `external-services`（由 web crate 开启）需要在 manager 取得所有权后再拿一份句柄；
        // feature 关闭时这个 clone 不存在，因此单 crate 构建下不会触发 redundant_clone。
        #[cfg(feature = "external-services")]
        let app_service_storage_for_external = app_service_storage.clone();
        let app_service_manager = Arc::new(
            crate::application_service::ApplicationServiceManager::new(
                app_service_storage,
                app_service_event_reader.clone(),
                config.server.get_server_name().to_owned(),
            )
            .with_room_store(app_service_room_store),
        );
        // 上游 `task_scheduler.max_concurrent_tasks`（默认 5，见 #20230）在本仓的落点：
        // 本仓没有上游那个通用的 `TaskScheduler`，最接近的容量旋钮是 AS 调度器的
        // 「每 tick 最多派发多少个 AS」（tick 内是顺序 await，故为派发量而非并发量）。
        let app_service_scheduler =
            Arc::new(crate::application_service::ApplicationServiceScheduler::with_max_services_per_tick(
                app_service_manager.clone(),
                config.task_scheduler.max_concurrent_tasks,
            ));
        #[cfg(feature = "external-services")]
        let external_service_integration =
            Arc::new(crate::external_service_integration::ExternalServiceIntegration::new(
                app_service_storage_for_external,
                config.server.get_server_name().to_owned(),
            ));

        let should_start_app_service_scheduler =
            should_run_global_maintenance(&config.worker) && !config.server.app_service_config_files.is_empty();
        if should_start_app_service_scheduler {
            drop(app_service_scheduler.clone().start(shutdown_token.clone()));
        } else {
            ::tracing::info!(
                worker_type = current_instance_worker_type(&config.worker).as_str(),
                maintenance_owner = global_maintenance_owner(&config.worker).as_str(),
                has_app_service_configs = !config.server.app_service_config_files.is_empty(),
                "Skipping application service scheduler startup on this worker instance"
            );
        }

        let worker_storage: Arc<dyn synapse_storage::worker::WorkerStoreApi> =
            Arc::new(synapse_storage::worker::WorkerStorage::new(pool));
        // WORK-04: worker 注册/心跳会写入 HealthChecker，选题时也据其健康度过
        // 滤；此前该子系统整体休眠（health_checker 恒为 None），现补齐接线。
        let health_checker = Arc::new(crate::worker::HealthChecker::new(crate::worker::HealthCheckConfig::default()));
        let mut worker_manager =
            crate::worker::WorkerManager::new(worker_storage.clone()).with_health_checker(health_checker.clone());
        // W-C: opt-in load balancing. Default off ⇒ `select_worker_for_task` keeps
        // taking the fallback path exactly as before, because an absent balancer is
        // what selects it (`manager.rs`, `if let Some(lb) = &self.load_balancer`).
        apply_load_balancing(&mut worker_manager, &config.worker.load_balancing);
        let worker_manager = Arc::new(worker_manager);

        // W-E: publish the topology reconciliation as gauges (topology_valid,
        // registered/missing/stale counts, per-instance heartbeat age) so an alert
        // can fire on "the deployment is not what it says it is" without anyone
        // polling an endpoint. Only when workers are enabled: a monolith has no
        // registry, and a constant "valid" series would be coverage theatre.
        if config.worker.enabled {
            crate::worker::spawn_worker_topology_metrics(
                worker_manager.clone(),
                config.worker.clone(),
                metrics,
                shutdown_token.clone(),
            );
        }

        // 驱动周期性活性探测（心跳超时 → Unhealthy），随进程 shutdown 一起停止。
        let (health_shutdown_tx, health_shutdown_rx) = tokio::sync::mpsc::channel::<()>(1);
        tokio::spawn(async move {
            health_checker.start_periodic_checks(health_shutdown_rx).await;
        });
        let shutdown_signal = shutdown_token.clone();
        tokio::spawn(async move {
            shutdown_signal.cancelled().await;
            let _unused = health_shutdown_tx.send(()).await;
        });

        let admin_media_storage = Arc::new(AdminMediaStorage::new(pool));
        let quarantine_change_storage = Arc::new(QuarantinedMediaChangeStorage::new(pool));
        let admin_media_service = Arc::new(crate::admin_media_service::AdminMediaService::new(
            admin_media_storage,
            quarantine_change_storage,
            user_service.clone(),
            config.server.get_server_name().to_owned(),
        ));
        let rate_limit_storage = Arc::new(RateLimitStorage::new(pool));
        let admin_security_service = Arc::new(crate::admin_security_service::AdminSecurityService::new(
            user_storage.clone(),
            rate_limit_storage,
            cache.clone(),
        ));
        let admin_server_service = Arc::new(crate::admin_server_service::AdminServerService::new(pool.clone()));
        let admin_token_service = Arc::new(crate::admin_token_service::AdminTokenService::new(
            Arc::new(AccessTokenStorage::new(pool)),
            refresh_token_storage.clone(),
            registration_token_service.clone(),
            cache.clone(),
        ));

        let admin_user_service = Arc::new(
            crate::admin_user_service::AdminUserService::new(
                pool.clone(),
                user_service.clone(),
                user_storage.clone(),
                Arc::new(DeviceStorage::new(pool)),
                Arc::new(RoomStorage::new(pool)),
                Arc::new(RoomMemberStorage::new(pool, config.server.get_server_name())),
                config.server.name.clone(),
            )
            .with_evict_concurrency(config.server.admin_evict_max_concurrency)
            .with_evict_page_size(config.server.admin_evict_page_size),
        );

        Self {
            user: AdminUserServices {
                admin_registration_service,
                admin_user_service,
                email_verification_service,
                admin_token_service,
                refresh_token_service,
                registration_token_service,
            },
            federation: AdminFederationServices { admin_federation_service, federation_blacklist_service },
            media: AdminMediaServices { admin_media_service, media_quota_service },
            security: AdminSecurityServices {
                admin_security_service,
                captcha_service,
                admin_audit_service,
                admin_server_service,
                telemetry_alert_service,
            },
            modules: AdminModuleServices {
                feature_flag_service,
                event_report_service,
                delayed_event_storage,
                delayed_event_service,
                e2ee_audit_service,
                background_update_service,
                module_storage,
                module_service,
                account_validity_service,
                retention_service,
                event_archive_service,
                push_notification_service,
                app_service_manager,
                app_service_scheduler,
                policy_service: Arc::new(crate::policy_service::PolicyService::new(config.policy_server.clone())),
                #[cfg(feature = "external-services")]
                external_service_integration,
                rendezvous_service,
                login_token_storage,
                login_token_service,
                worker_manager,
            },
        }
    }
}
