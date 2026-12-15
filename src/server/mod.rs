use crate::common::config::Config;
use crate::common::{start_config_watcher, RateLimitConfigFile, RateLimitConfigManager};
use crate::tasks::ScheduledTasks;
#[cfg(test)]
use axum::http::StatusCode;
use axum::{middleware, routing::get, Extension, Router};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use synapse_common::current_timestamp_millis;
use synapse_services::worker::topology_validator::{
    current_instance_worker_type, global_maintenance_owner, should_run_global_maintenance,
};
use synapse_web::middleware::{
    check_cors_security, log_cors_security_report, set_bind_address, set_config_allowed_origins,
    set_trust_forwarded_headers, validate_bind_address_for_dev_mode,
};
use synapse_web::AppState;
use tokio::signal;

use synapse_storage::*;

#[cfg(test)]
use prometheus::render_appservice_scheduler_prometheus_metrics;
use prometheus::{prometheus_auth_middleware, render_prometheus_metrics, PrometheusAuth, PrometheusMetricsState};
#[cfg(test)]
use synapse_web::routes::telemetry::AppserviceSchedulerTelemetrySummary;
// `summarize_appservice_scheduler_metrics` 只在 `feature = "test-utils"` 的测试里用到
//（`server/tests.rs` 经 `use super::*` 取用），默认档没有调用点，故按需收窄导入。
#[cfg(all(test, feature = "test-utils"))]
use synapse_web::routes::telemetry::summarize_appservice_scheduler_metrics;
use worker_check::worker_replication_secret_check;

mod construct;
mod database;
mod prometheus;
mod router;
mod services;
mod startup_tasks;
mod tuning;
mod worker_check;

/// The **production** router assembly: [`synapse_web::routes::create_router`]
/// wrapped in the six server-level layers (body limit, HTTP RED metrics,
/// request debug, request timeout, tracing, 413→`M_TOO_LARGE`).
///
/// Re-exported so tests can drive the same stack the server serves: the web
/// crate's `create_router` alone omits every one of those layers, and for a long
/// time the whole integration suite (and the manual perf probes) assembled the
/// app that way, leaving the layers unexercised. See
/// `tests/integration/server_router_assembly_tests.rs` and P-19 in
/// `docs/synapse-rust-vs-synapse-comparison.md`.
pub use router::build_router;
/// The `telemetry` module.
pub mod telemetry;

use tuning::*;

/// The `SynapseServer` struct.
pub struct SynapseServer {
    app_state: Arc<AppState>,
    router: Router,
    address: SocketAddr,
    federation_address: SocketAddr,
    media_path: std::path::PathBuf,
    scheduled_tasks: Arc<ScheduledTasks>,
    _rate_limit_config_manager: Option<Arc<RateLimitConfigManager>>,
    _config_watcher_handle: Option<tokio::task::JoinHandle<()>>,
}

impl SynapseServer {
    /// Run the server event loop.
    /// Run the server event loop.
    pub async fn run(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.log_startup_banner();

        if let Err(e) = self.warmup().await {
            ::tracing::warn!("Warmup encountered minor errors: {}", e);
        }

        let (current_worker_type, maintenance_owner, maintenance_runtime_enabled, run_global_maintenance) =
            self.eval_maintenance_state();
        ::tracing::info!(
            worker_type = current_worker_type.as_str(),
            maintenance_owner = maintenance_owner.as_str(),
            maintenance_runtime_enabled,
            run_global_maintenance,
            "Evaluated global maintenance task ownership"
        );

        // W-H: the root binary can now run *as a worker role* (reverse-proxied
        // per `owned_route_prefixes`). It must announce itself the same way
        // `synapse_worker` always has, otherwise `runtime.missing` would list
        // every such instance and no proxy could be pointed at it. No-op for
        // master and for `worker.enabled = false`, so single-process deployments
        // are unchanged.
        let _instance_heartbeat = crate::worker::heartbeat::spawn_instance_heartbeat(
            &self.app_state.services.core.config.worker,
            self.address.port(),
            self.app_state.services.shutdown_token.clone(),
        );

        if run_global_maintenance {
            self.start_scheduled_maintenance_tasks().await;
        } else {
            ::tracing::info!(
                worker_type = current_worker_type.as_str(),
                maintenance_owner = maintenance_owner.as_str(),
                maintenance_runtime_enabled,
                "Skipping global maintenance tasks on this worker instance"
            );
        }

        if run_global_maintenance {
            self.spawn_retention_and_megolm_cleanup_task()?;
        }

        let router = self.router.clone();
        let fed_router = self.router.clone();
        // Reuse the shutdown broadcast sender wired into AppState at
        // construction time. `POST /_synapse/admin/v1/restart` sends on this
        // channel to trigger a graceful shutdown.
        let shutdown_tx = self
            .app_state
            .shutdown_signal
            .clone()
            .ok_or("shutdown signal must be wired into AppState at construction time")?;

        let client_listener = tokio::net::TcpListener::bind(self.address).await?;
        let federation_listener = tokio::net::TcpListener::bind(self.federation_address).await?;
        let prometheus_listener = self.bind_prometheus_listener_if_enabled().await?;

        let (client_tx, client_rx) = tokio::sync::oneshot::channel();
        let (fed_tx, fed_rx) = tokio::sync::oneshot::channel();
        let (prom_tx, prom_rx) = tokio::sync::oneshot::channel();
        let mut shutdown_rx1 = shutdown_tx.subscribe();
        let mut shutdown_rx2 = shutdown_tx.subscribe();
        let mut shutdown_rx3 = shutdown_tx.subscribe();
        // T03 MSC4140: dedicated shutdown receiver for delayed-event dispatcher
        // (separate from shutdown_rx6 used by Megolm session cleanup to avoid move conflict)
        let mut shutdown_rx_delayed = shutdown_tx.subscribe();
        let mut shutdown_rx_drain_gate = shutdown_tx.subscribe();

        if run_global_maintenance {
            self.spawn_background_scheduler_task(&shutdown_tx);
        }
        // IMP-01（MSC2228）：自毁事件 sweeper。同属"全局维护"职责 —— 多实例部署时只让
        // 主进程抹除，避免每个实例各自 redact 同一批事件。
        if run_global_maintenance {
            self.spawn_self_destruct_task(&shutdown_tx);
        }
        // UG-11: upstream's `_user_parter_loop`. Deactivation enqueues an account
        // in `user_pending_deactivations` and returns; this task drains the queue
        // so a user in thousands of rooms cannot block the request. It runs in its
        // own task (not with the maintenance batch above) because one huge account
        // must not delay the retention/media/federation ticks.
        if run_global_maintenance {
            self.spawn_pending_parting_task(&shutdown_tx);
        }
        if run_global_maintenance {
            self.spawn_dehydrated_device_cleanup_task(&shutdown_tx);
        }

        // B-7：部署形态的隐私事实必须在启动时就喊出来。
        // `server.megolm_device_id` 一旦配置，服务端就以该设备身份持有房间密钥，
        // **能读所有加密房间** —— 端到端加密对该部署不成立。
        // 之前这条事实只存在于配置文件里：日志安静、探针看不到，于是
        // 「我们的私聊是 E2EE」与「这台机器握着所有房间密钥」可以同时成立而无人察觉。
        {
            let server_config = self.app_state.services.core.config.server.clone();
            if server_config.server_holds_room_keys() {
                ::tracing::error!(
                    target: "security_audit",
                    event = "server_holds_room_keys",
                    megolm_device_id = server_config.megolm_device_id.as_deref().unwrap_or(""),
                    "SECURITY: server-side Megolm is ENABLED — this deployment holds room keys and \
                     CAN READ every encrypted room. End-to-end encryption does NOT hold against the \
                     server. Exclude this deployment from any E2EE privacy claim. \
                     Unset server.megolm_device_id to turn it off."
                );
            } else {
                ::tracing::info!(
                    target: "security_audit",
                    event = "server_holds_no_room_keys",
                    "Server-side Megolm is disabled: this deployment does not hold room keys"
                );
            }
        }

        if run_global_maintenance {
            self.spawn_megolm_cleanup_task(&shutdown_tx);
        }

        if run_global_maintenance {
            self.spawn_server_megolm_rotation_task().await;
        }

        if run_global_maintenance {
            self.spawn_table_pruning_task(&shutdown_tx);
        }

        tokio::spawn(async move {
            axum::serve(client_listener, router.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move {
                    shutdown_rx1.recv().await.ok();
                })
                .await
                .ok();
            let _unused = client_tx.send(());
        });

        // T03 MSC4140: Delayed event dispatcher — polls scheduled events and injects them
        // into the room's message pipeline. Uses Redis distributed lock to prevent duplicate dispatch.
        //
        // W-I ownership: the dispatcher writes the room DAG **without an HTTP request**, so
        // no route mapping can attribute it to `worker.stream_writers.events`. Ownership is
        // decided by process instead (`owns_events_dispatch`): with forwarding on, only the
        // configured `events` writer dispatches, because any other instance would be a
        // second writer of `events` — duplicate federation broadcast included. With
        // forwarding off (the default) it returns `true` everywhere, so the pre-existing
        // "every process may dispatch, the Redis lock arbitrates" behaviour is unchanged.
        //
        // Implemented as a `select!` guard rather than an `if` around the spawn so the task
        // keeps exactly one exit path (shutdown) and the diff stays readable: when the
        // guard is false the tick branch is disabled and the task does nothing but wait.
        let owns_dispatch =
            synapse_services::worker::write_streams::owns_events_dispatch(&self.app_state.services.core.config.worker);
        if !owns_dispatch {
            ::tracing::info!(
                "MSC4140 delayed-event dispatcher is inert on this instance: it is not the configured \
                 `worker.stream_writers.events` writer, and dispatching here would make it a second \
                 writer of the room DAG"
            );
        }
        let delayed_event_storage = self.app_state.services.admin.modules.delayed_event_storage.clone();
        let room_service = self.app_state.services.rooms.room_service.clone();
        let cache = self.app_state.services.core.cache.clone();
        let server_name = self.app_state.services.core.server_name.clone();
        let delayed_event_dispatch_interval =
            self.app_state.services.core.config.server.delayed_event_dispatch_interval_secs;
        let dispatch_interval_secs = if delayed_event_dispatch_interval > 0 {
            delayed_event_dispatch_interval
        } else {
            DEFAULT_DELAYED_EVENT_DISPATCH_INTERVAL_SECS
        };
        tokio::spawn(async move {
            let mut interval_timer = tokio::time::interval(tokio::time::Duration::from_secs(dispatch_interval_secs));
            interval_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval_timer.tick().await; // skip immediate tick after startup

            loop {
                tokio::select! {
                    _ = interval_timer.tick(), if owns_dispatch => {
                        let cycle_start = Instant::now();
                        let now_ms = current_timestamp_millis();

                        // Fetch due events from storage
                        let due_events = match delayed_event_storage.get_due_events(now_ms, DELAYED_EVENT_DISPATCH_BATCH_SIZE).await {
                            Ok(events) => events,
                            Err(e) => {
                                ::tracing::error!("Failed to get due delayed events: {}", e);
                                continue;
                            }
                        };

                        if due_events.is_empty() {
                            continue;
                        }

                        let mut dispatched: u64 = 0;
                        let mut errors: u64 = 0;
                        let mut skipped_contention: u64 = 0;

                        for event in due_events {
                            if event.status != "pending" {
                                continue;
                            }

                            // Use distributed lock to prevent duplicate dispatch across instances
                            let lock_key = format!("delayed:event:dispatch:{}", event.id);
                            let lock_acquired = cache.try_acquire_lock(&lock_key, 30).await.unwrap_or(false);

                            if !lock_acquired {
                                skipped_contention += 1;
                                continue;
                            }

                            // Dispatch the event (extracted to
                            // `room::scheduled_dispatch` so it is testable and so
                            // this file stops growing). That helper also applies
                            // MSC4354's sticky TTL after a scheduled *message*
                            // is sent; a scheduled state event can never carry one
                            // (rejected at scheduling time).
                            let send_result = synapse_services::room::scheduled_dispatch::dispatch_due_event(
                                &room_service,
                                &server_name,
                                &event,
                            )
                            .await;

                            match send_result {
                                Ok(_) => {
                                    let marked = delayed_event_storage.mark_sent(event.id).await;
                                    if marked.as_ref().is_ok_and(|sent| *sent) {
                                        dispatched += 1;
                                        ::tracing::debug!("MSC4140 dispatched delayed event {}", event.id);
                                    } else if let Err(e) = marked {
                                        ::tracing::error!("Failed to mark delayed event {} as sent: {}", event.id, e);
                                        errors += 1;
                                    }
                                }
                                Err(e) => {
                                    ::tracing::error!("Failed to dispatch delayed event {}: {}", event.id, e);
                                    errors += 1;
                                }
                            }

                            // Release lock (TTL handles it, but explicit release is cleaner)
                            cache.release_lock(&lock_key).await;
                        }

                        ::tracing::info!(
                            "[MSC4140] delayed_event_dispatch: dispatched={}, errors={}, contention_skipped={}, elapsed_ms={:?}",
                            dispatched,
                            errors,
                            skipped_contention,
                            cycle_start.elapsed()
                        );
                    }
                    _ = shutdown_rx_delayed.recv() => {
                        ::tracing::info!("Delayed event dispatcher shutting down");
                        break;
                    }
                }
            }
        });

        tokio::spawn(async move {
            axum::serve(federation_listener, fed_router.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move {
                    shutdown_rx2.recv().await.ok();
                })
                .await
                .ok();
            let _unused = fed_tx.send(());
        });

        if let Some(prometheus_listener) = prometheus_listener {
            let prometheus_config = &self.app_state.services.core.config.prometheus;
            let prometheus_path = prometheus_config.path.clone();
            let metrics_state = PrometheusMetricsState {
                metrics: self.app_state.services.core.metrics.clone(),
                app_service_manager: self.app_state.services.admin.modules.app_service_manager.clone(),
            };
            let prometheus_auth = PrometheusAuth::from_env(prometheus_config.public);
            match &prometheus_auth {
                PrometheusAuth::Token(_) => {
                    ::tracing::info!("Prometheus /metrics 已启用 Bearer Token 鉴权");
                }
                PrometheusAuth::Public => {
                    ::tracing::warn!(
                        "Prometheus /metrics 允许匿名抓取（prometheus.public = true）—— 指标会暴露业务规模，请确认抓取端口不可从公网访问"
                    );
                }
                PrometheusAuth::Disabled => {
                    ::tracing::warn!(
                        "Prometheus /metrics 未配置凭据：所有请求将返回 401。请设置 PROMETHEUS_AUTH_TOKEN（或 PROMETHEUS_AUTH_TOKEN_FILE），或显式配置 prometheus.public = true 以允许匿名抓取"
                    );
                }
            }
            let prometheus_router = Router::new()
                .route(&prometheus_path, get(render_prometheus_metrics))
                .with_state(metrics_state)
                .layer(middleware::from_fn(prometheus_auth_middleware))
                .layer(Extension(prometheus_auth));

            tokio::spawn(async move {
                axum::serve(prometheus_listener, prometheus_router.into_make_service())
                    .with_graceful_shutdown(async move {
                        shutdown_rx3.recv().await.ok();
                    })
                    .await
                    .ok();
                let _unused = prom_tx.send(());
            });
        } else {
            let _unused = prom_tx.send(());
        }

        ::tracing::info!("[启动完成] ✅ Synapse Rust Matrix Server 已启动并准备接受请求 (4/4 阶段全部完成)");

        self.spawn_shutdown_signal_listener(shutdown_tx.clone());
        shutdown_rx_drain_gate.recv().await.ok();

        // Wait for all listeners to drain, with a hard cap to prevent
        // long-polling endpoints (e.g. /sync with 90s+ timeout) from blocking
        // rolling updates indefinitely.
        let configured_drain_secs = self.app_state.services.core.config.server.drain_timeout_secs;
        Self::await_listeners_drained(client_rx, fed_rx, prom_rx, configured_drain_secs).await;
        if let Some(subscriber) =
            self.app_state.services.core.cache.invalidation_manager().and_then(|manager| manager.subscriber())
        {
            subscriber.stop(); // P3-1: 停掉缓存失效订阅器（`stop()` 此前零调用，退出阶段仍在重连）
        }
        ::tracing::info!("Servers shutdown complete");

        self.log_worker_exit_summary();
        Ok(())
    }

    async fn warmup(&self) -> Result<(), Box<dyn std::error::Error>> {
        let pool = self.app_state.services.account.user_storage.pool();

        ::tracing::info!("Performing system warmup...");

        // R4 ①：字面量 `1` 与 `COUNT(*)` 都无关系来源 ⇒ 断言（计数恒非空）。
        sqlx::query_scalar!(r#"SELECT 1 AS "health_check!""#).fetch_one(&**pool).await?;

        // INF-05：用规划器估算 `pg_class.reltuples` 代替全表 `COUNT(*)`，避免启动时
        // 在大表上做全表扫描。`reltuples = -1` 表示该表从未 ANALYZE，按 0 处理。
        let user_count_estimate: i64 = sqlx::query_scalar!(
            r#"SELECT reltuples::BIGINT AS "reltuples!" FROM pg_class WHERE relname = 'users' AND relkind = 'r' LIMIT 1"#,
        )
        .fetch_optional(&**pool)
        .await?
        .unwrap_or(-1)
        .max(0);
        ::tracing::info!(user_count_estimate, "warmup: users 表行数估算 (pg_class.reltuples)");

        #[cfg(feature = "saml-sso")]
        {
            if let Err(e) = self.app_state.services.sso.saml_service.hydrate_runtime_overrides().await {
                ::tracing::warn!(
                    "Failed to hydrate SAML runtime config overrides: {}. Continuing with base config.",
                    e
                );
            }
        }

        ::tracing::info!("Warmup completed successfully.");
        Ok(())
    }

    /// Emit the structured "[启动阶段 4/4]" startup banner describing the
    /// active listeners and the media storage path. Extracted from `run()` so
    /// that the boot sequence body stays focused on sequencing.
    fn log_startup_banner(&self) {
        ::tracing::info!("[启动阶段 4/4] 正在启动 Synapse Rust Matrix Server...");
        ::tracing::info!("[启动阶段 4/4] Server name: {}", self.app_state.services.core.server_name);
        ::tracing::info!("[启动阶段 4/4] Listening on (Client API): {}", self.address);
        ::tracing::info!("[启动阶段 4/4] Listening on (Federation): {}", self.federation_address);
        if self.app_state.services.core.config.prometheus.enabled {
            ::tracing::info!(
                "[启动阶段 4/4] Listening on (Prometheus): {}:{}{}",
                self.app_state.services.core.config.server.host,
                self.app_state.services.core.config.prometheus.port,
                self.app_state.services.core.config.prometheus.path
            );
        }
        ::tracing::info!("[启动阶段 4/4] Media storage: {}", self.media_path.display());
    }

    /// Wait for the client, federation, and prometheus listeners to report graceful drain
    /// completion, with a hard timeout cap (long-polling `/sync` must not block rolling updates).
    /// `configured_drain_secs == 0` falls back to the default `DRAIN_TIMEOUT_SECS`.
    async fn await_listeners_drained(
        client_rx: tokio::sync::oneshot::Receiver<()>,
        fed_rx: tokio::sync::oneshot::Receiver<()>,
        prom_rx: tokio::sync::oneshot::Receiver<()>,
        configured_drain_secs: u64,
    ) {
        let drain_secs = if configured_drain_secs > 0 { configured_drain_secs } else { DRAIN_TIMEOUT_SECS };
        let drain_timeout = Duration::from_secs(drain_secs);
        let drain_result = tokio::time::timeout(drain_timeout, async {
            client_rx.await.ok();
            fed_rx.await.ok();
            prom_rx.await.ok();
        })
        .await;
        if drain_result.is_err() {
            ::tracing::warn!(
                target: "shutdown",
                "Graceful drain timed out after {drain_timeout:?} — forcing exit with in-flight requests"
            );
        }
    }

    /// Evaluate whether the current worker instance owns global maintenance tasks.
    ///
    /// Returns `(worker_type, maintenance_owner, maintenance_runtime_enabled, run_global_maintenance)`.
    /// Extracted from `run()` so the policy logic is independently reviewable
    /// and unit-testable without booting the whole server.
    fn eval_maintenance_state(&self) -> (String, String, bool, bool) {
        let worker_config = &self.app_state.services.core.config.worker;
        let current_worker_type = current_instance_worker_type(worker_config).as_str().to_string();
        let maintenance_owner = global_maintenance_owner(worker_config).as_str().to_string();
        let maintenance_runtime_enabled = global_maintenance_tasks_enabled();
        let run_global_maintenance = should_run_global_maintenance(worker_config) && maintenance_runtime_enabled;
        (current_worker_type, maintenance_owner, maintenance_runtime_enabled, run_global_maintenance)
    }

    /// Bind the Prometheus metrics listener if `prometheus.enabled` is true in config.
    ///
    /// Extracted from `run()` so the bind path is testable in isolation and
    /// the conditional listener setup is obvious at the call site.
    async fn bind_prometheus_listener_if_enabled(
        &self,
    ) -> Result<Option<tokio::net::TcpListener>, Box<dyn std::error::Error>> {
        let prometheus_config = &self.app_state.services.core.config.prometheus;
        if !prometheus_config.enabled {
            return Ok(None);
        }
        let listener = tokio::net::TcpListener::bind(format!(
            "{}:{}",
            self.app_state.services.core.config.server.host, prometheus_config.port
        ))
        .await?;
        Ok(Some(listener))
    }

    /// Emit a final structured log line capturing worker identity and restart count.
    ///
    /// Distinguishes crash-loop-prone worker types (`federation_reader`,
    /// `federation_sender`, `pusher`) at WARN level from routine shutdowns at
    /// INFO level. Extracted from `run()` so the audit-friendly summary is
    /// independently reviewable.
    fn log_worker_exit_summary(&self) {
        let worker_instance = std::env::var("WORKER_INSTANCE_NAME").unwrap_or_else(|_| "master".to_string());
        let restart_count = std::env::var("RESTART_COUNT").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
        match worker_instance.as_str() {
            "federation_reader" | "federation_sender" | "pusher" => {
                ::tracing::warn!(
                    target: "worker_exit",
                    worker_instance = %worker_instance,
                    restart_count = %restart_count,
                    "Worker exiting — check container restart policy and upstream logs for crash-loop evidence"
                );
            }
            _ => {
                ::tracing::info!(
                    target: "worker_exit",
                    worker_instance = %worker_instance,
                    restart_count = %restart_count,
                    "Worker shutdown complete"
                );
            }
        }
    }

    /// Spawn the SIGINT/SIGTERM/Ctrl+C handler that triggers a graceful shutdown.
    ///
    /// Extracted from `run()` so the signal-path wiring is a one-liner at the
    /// call site and the underlying `spawn_shutdown_signal_handler` free
    /// function remains the single source of truth for the signal semantics.
    fn spawn_shutdown_signal_listener(&self, shutdown_tx: tokio::sync::broadcast::Sender<()>) {
        let shutdown_token = self.app_state.services.shutdown_token.clone();
        let worker_instance = std::env::var("WORKER_INSTANCE_NAME").unwrap_or_else(|_| "master".to_string());
        let start_ts = current_timestamp_millis();
        tokio::spawn(spawn_shutdown_signal_handler(shutdown_tx, shutdown_token, worker_instance, start_ts));
    }
}

/// Handle SIGINT / SIGTERM / Ctrl+C by notifying the shutdown channel and
/// cancelling the GracefulShutdownToken. Extracted from `run()` so the signal
/// logic is independently testable and audit-friendly.
async fn spawn_shutdown_signal_handler(
    shutdown_tx_signal: tokio::sync::broadcast::Sender<()>,
    shutdown_token: tokio_util::sync::CancellationToken,
    worker_instance: String,
    start_ts: i64,
) {
    let sig = tokio::select! {
        _ = signal::ctrl_c() => "SIGINT",
        sig = async {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{signal, SignalKind};
                let mut sigterm = signal(SignalKind::terminate()).ok()?;
                sigterm.recv().await?;
                Some("SIGTERM")
            }
            #[cfg(not(unix))]
            None::<&str>
        } => sig.unwrap_or("SIGTERM"),
    };
    let uptime_secs = (current_timestamp_millis() - start_ts) / 1000;
    ::tracing::warn!(
        target: "shutdown",
        signal = %sig,
        worker_instance = %worker_instance,
        uptime_secs = %uptime_secs,
        "Shutdown signal received — draining listeners"
    );
    let _unused = shutdown_tx_signal.send(());
    shutdown_token.cancel();
}

#[cfg(test)]
mod tests;
