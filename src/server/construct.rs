//! `SynapseServer::new` 的装配逻辑（配置校验、连接池、路由与后台句柄）。

use super::*;

impl SynapseServer {
    /// Create a new [`SynapseServer`] instance.
    /// Create a new [`SynapseServer`] instance.
    pub async fn new(config: Config) -> Result<Self, Box<dyn std::error::Error>> {
        // Make CORS origins from homeserver.yaml visible to the security check
        // BEFORE we run validation, so operators don't have to also set
        // ALLOWED_ORIGINS env var when they have already configured the file.
        set_config_allowed_origins(config.cors.allowed_origins.clone());
        set_bind_address(config.server.host.clone());

        let trust_forwarded = std::env::var("TRUST_FORWARDED_HEADERS")
            .unwrap_or_else(|_| "false".to_string())
            .parse::<bool>()
            .unwrap_or(false);
        set_trust_forwarded_headers(trust_forwarded);

        let cors_report = check_cors_security();
        log_cors_security_report(&cors_report);

        if !cors_report.errors.is_empty() {
            let e = cors_report.errors.join("; ");
            ::tracing::error!("CORS configuration validation failed: {}", e);
            return Err(e.into());
        }

        // SEC-07：开发模式绑到非回环地址是**启动期**错误，不是告警 ——
        // 打印一行 warn 后继续跑，等于让放宽后的 CORS 直接对外。
        if let Err(e) = validate_bind_address_for_dev_mode(&config.server.host) {
            ::tracing::error!("{}", e);
            return Err(e.into());
        }

        let pool = match database::build_database_pool(&config).await {
            Ok(pool) => pool,
            Err(e) => {
                tracing::error!("Failed to initialize database: {e}");
                std::process::exit(1);
            }
        };
        let pool = Arc::new(pool);

        // Validate TOKEN_HASH_SECRET before accepting any requests.
        // In production, a missing or weak secret is a fatal startup error.
        if let Err(e) = synapse_common::crypto::validate_token_hash_secret() {
            return Err(format!("FATAL: {e}").into());
        }
        ::tracing::info!("[启动阶段 2/4] 安全密钥校验通过 (TOKEN_HASH_SECRET)");

        // Validate the worker HTTP replication secret before that surface can be
        // reached. `replication_http_auth_middleware` accepts a single shared secret
        // for replication positions, the event stream and worker/task state, so a
        // value published in this repository (e.g. the `worker_replication_secret_2026`
        // test fixture) is an authentication bypass, not a cosmetic issue. Fatal in
        // release builds only: the check is skipped entirely unless the worker surface
        // is mounted (`worker.enabled && worker.replication.http.enabled`), and dev
        // configs legitimately use short fixtures.
        // Topology validation below only logs this condition as a warning, so it
        // cannot gate startup on its own.
        if let Err(e) = worker_replication_secret_check(&config.worker) {
            return Err(format!("FATAL: {e}").into());
        }
        ::tracing::info!("[启动阶段 2/4] 安全密钥校验通过 (worker.replication.http)");

        ::tracing::info!("[启动阶段 2/4] 构建服务容器 (services + cache + redis)...");
        let (services, cache, redis_pool_option) = services::build_service_container(&pool, &config).await?;
        ::tracing::info!("[启动阶段 2/4] 服务容器构建完成");

        // Startup topology validation — ensures worker configuration is consistent before proceeding
        {
            // `redis.enabled` is passed separately: it lives outside `WorkerConfig`, and
            // it decides whether a forwarded `events` / `to_device` write can still wake
            // a reader's `/sync` long-poll (design doc §4.5).
            let topology =
                synapse_services::worker::topology_gate::check_startup_topology(&config.worker, config.redis.enabled);
            topology.validation.log();
            if let Some(reason) = &topology.fatal {
                // W-B: `worker.topology.strict` escalates the advisory verdict to a
                // refusal to start, mirroring `worker_replication_secret_check` above.
                // Off by default on purpose — an existing deployment carrying a latent
                // (and so far harmless) configuration problem must keep starting.
                return Err(format!("FATAL: worker topology validation failed: {reason}").into());
            }
            if !topology.validation.valid {
                ::tracing::warn!(
                    "Topology validation failed — check worker configuration. \
                     The server will continue to start, but the worker topology may be misconfigured. \
                     Set worker.topology.strict=true to make this fatal."
                );
            }
        }
        if !config.server.app_service_config_files.is_empty() {
            let imported_services = services
                .admin
                .modules
                .app_service_manager
                .load_from_config_files(&config.server.app_service_config_files)
                .await?;
            ::tracing::info!(
                imported = imported_services.len(),
                "Imported application service configs from app_service_config_files"
            );
        }
        let app_state = Arc::new(AppState::new(services, cache));

        // Create the graceful-shutdown broadcast channel early so it can be
        // wired into AppState. This allows `POST /_synapse/admin/v1/restart`
        // to trigger a clean shutdown that the process manager (Docker /
        // systemd) can restart from.
        let (shutdown_tx, _) = tokio::sync::broadcast::channel::<()>(SHUTDOWN_BROADCAST_CAPACITY);
        let app_state = Arc::new((*app_state).clone().with_shutdown_signal(shutdown_tx.clone()));

        let rate_limit_config_path = std::path::PathBuf::from(
            std::env::var("RATE_LIMIT_CONFIG_PATH").unwrap_or_else(|_| "/app/config/rate_limit.yaml".to_string()),
        );

        // Fallback used when the dedicated file is missing or unparseable:
        // honour the `rate_limit:` section of `homeserver.yaml` instead of
        // hard-coded `Default` values.
        //
        // Previously this path built `RateLimitConfigFile::default()`, so an
        // operator who declared limits in homeserver.yaml (the documented place)
        // had them silently replaced by built-in constants — neither file was
        // read. `trusted_proxies` / `trust_forwarded` now flow through too.
        //
        // `RateLimitConfigFile` remains the single in-memory representation the
        // middleware consults; this merely seeds it from the runtime view.
        let fallback_from_homeserver = |path: &std::path::Path, why: &str| -> (Arc<RateLimitConfigManager>, u64) {
            let converted = RateLimitConfigFile::from(&config.rate_limit);
            let reload_secs = converted.reload_interval_seconds;
            let manager = Arc::new(RateLimitConfigManager::new(converted, path.to_path_buf()));
            ::tracing::warn!(
                target: "security_audit",
                event = "rate_limit_config_fallback",
                path = %path.display(),
                reason = why,
                "限流配置以 homeserver.yaml 的 rate_limit 段为准（{}）；                 rate_limit_config_source_is_file=0 表示专题文件未生效",
                why
            );
            (manager, reload_secs)
        };

        let (rate_limit_config_manager, config_watcher_handle) = if rate_limit_config_path.exists() {
            match RateLimitConfigManager::from_file(&rate_limit_config_path).await {
                Ok(manager) => {
                    let manager = Arc::new(manager);
                    let config = manager.get_config();
                    let handle = start_config_watcher(manager.clone(), config.reload_interval_seconds).await;
                    ::tracing::info!("[启动阶段 3/4] 限流配置加载完成: {:?}", rate_limit_config_path);
                    (Some(manager), Some(handle))
                }
                Err(e) => {
                    // Degraded: the operator's file exists but could not be
                    // parsed. Log at error level (not warn) and surface it via
                    // `rate_limit_config_degraded` + /health so it cannot go
                    // unnoticed in production.
                    ::tracing::error!(
                        target: "security_audit",
                        event = "rate_limit_config_degraded",
                        path = %rate_limit_config_path.display(),
                        error = %e,
                        "[启动阶段 3/4] 限流配置解析失败，回退到 homeserver.yaml 的 rate_limit 段"
                    );
                    let (manager, reload_secs) = fallback_from_homeserver(&rate_limit_config_path, "parse error");
                    // Keep the watcher running: the file is present but broken,
                    // so a fix should be picked up without a restart.
                    let handle = start_config_watcher(manager.clone(), reload_secs).await;
                    (Some(manager), Some(handle))
                }
            }
        } else {
            ::tracing::warn!(
                target: "security_audit",
                event = "rate_limit_config_fallback",
                path = %rate_limit_config_path.display(),
                "[启动阶段 3/4] 限流专题文件不存在，以 homeserver.yaml 的 rate_limit 段为准"
            );
            let (manager, reload_secs) = fallback_from_homeserver(&rate_limit_config_path, "file missing");
            // Watch anyway: if the dedicated file appears later (volume mounted
            // after boot, config-management catching up) it takes over without a
            // restart. Previously no watcher was started here, so the fallback
            // was permanent for the process lifetime.
            let handle = start_config_watcher(manager.clone(), reload_secs).await;
            (Some(manager), Some(handle))
        };

        let app_state = if let Some(ref manager) = rate_limit_config_manager {
            Arc::new((*app_state).clone().with_rate_limit_config(manager.clone()))
        } else {
            app_state
        };

        // Surface the effective source as a gauge so dashboards/alerts can
        // distinguish "config file in effect" from "built-in defaults in use".
        // `1` = file, `0` = degraded to defaults.
        {
            let manager = rate_limit_config_manager.as_ref();
            let is_file =
                manager.is_some_and(|m| m.degradation().source == crate::common::rate_limit_config::ConfigSource::File);
            app_state
                .services
                .core
                .metrics
                .register_gauge("rate_limit_config_source_is_file".to_string())
                .set(if is_file { 1.0 } else { 0.0 });
            if !is_file {
                ::tracing::error!(
                    target: "security_audit",
                    event = "rate_limit_config_degraded",
                    "_matrix_hint" = "rate_limit_config_source_is_file=0",
                    "限流配置未从文件生效：rate_limit_config_source_is_file=0，\
                     运维写入的规则已被内置默认值取代"
                );
            }
        }

        let scheduled_tasks = Arc::new(ScheduledTasks::from_config(
            Arc::new(Database::from_pool((*pool).clone(), redis_pool_option)),
            &config.server,
            Some(app_state.services.core.server_metrics.clone()),
        ));

        let address = format!("{}:{}", config.server.host, config.server.port).parse::<SocketAddr>()?;
        let federation_address =
            format!("{}:{}", config.server.host, config.federation.federation_port).parse::<SocketAddr>()?;
        let media_path = std::path::PathBuf::from(&config.server.media_path);

        let router = router::build_router((*app_state).clone(), &config);

        Ok(Self {
            app_state,
            router,
            address,
            federation_address,
            media_path,
            scheduled_tasks,
            _rate_limit_config_manager: rate_limit_config_manager,
            _config_watcher_handle: config_watcher_handle,
        })
    }
}
